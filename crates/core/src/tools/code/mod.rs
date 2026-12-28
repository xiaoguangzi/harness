//! `code`: the model writes JavaScript that calls its other tools as async
//! functions, so a chain or fan-out of calls takes one round trip and only
//! what the script prints comes back ("code mode"). On unless the
//! `code_mode` setting is `false`.
//!
//! Scripts run in one QuickJS context per tool, on a thread of its own
//! ([`engine`]), so what one defines the next can use. Each tool call a
//! script makes comes back here and runs on this task, through
//! [`crate::agent::run_nested`]: the hooks, permissions, scheduling guards
//! and task-locals (working directory, checkpoint, file tracker) of a direct
//! call all apply, and the frontend shows it as one.
//!
//! What a script sees is defined in `prelude.js`; [`signature`] tells the
//! model the types of the tools it can only reach from one. Which those are
//! ([`offered`]) stays the same however scripts go: the tools a request
//! declares come before everything else in it, so changing them between two
//! requests has the whole conversation read again uncached.

mod engine;
mod rewrite;
pub(crate) mod signature;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, ToolOutput, ToolRegistry, parse_input, scheduling, spill};
use engine::{Callable, End, Job, Reply, Session};

pub const NAME: &str = "code";

/// Bound fan-out (each glob may launch two subprocesses).
const MAX_CONCURRENT_CALLS: usize = 16;
/// The script's own execution time, not counting the time it waits for its
/// tool calls: those have their own timeouts.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
/// What the model gets back at most; the rest goes to a file.
const MAX_OUTPUT_BYTES: usize = 36_000;
/// How long a steered script may take to acknowledge `stop` before its
/// already-started calls are drained without waiting for its thread.
const STEER_STOP_GRACE: Duration = Duration::from_millis(500);
/// The images and PDF documents the script's calls returned that come back
/// with its output, at most.
const MAX_IMAGES: usize = 8;
const MAX_DOCUMENTS: usize = 4;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether conversations get the `code` tool (the `code_mode` setting).
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// What the signatures of the built-in tools, and of MCP servers' tools, may
/// take in the description. The rest are found in `ALL_TOOLS`.
const MAX_SIGNATURES_BYTES: usize = 6_000;

/// Tools for direct calls only, whose work goes on beyond a script. One that
/// waits for subagents can fail or time out around them and lose what they
/// report, and their prompts are prose with backticks and quotes.
const NOT_IN_SCRIPTS: [&str; 4] = ["agent", "message_agent", "stop_agent", "wait_tasks"];

/// Whether the model is offered the tool `name` itself besides `code`, where
/// `tools` has both. Commands and file changes are: they carry text of other
/// languages, which a script would have to escape, and with them there is
/// always a way to work without a script. So are the tools that steer the
/// conversation. Lookups are not, as they gain most from being combined,
/// unless there are no commands to fall back on.
pub fn offered(tools: &ToolRegistry, name: &str) -> bool {
    match name {
        NAME | "bash" | "bash_output" | "kill_shell" | "edit" | "write" => true,
        "ask_user_question" | "skill" | "tool_search" | "browser" => true,
        // When to save is in its description, which only a direct tool has.
        "memory_read" | "memory_save" | "memory_delete" => true,
        _ if NOT_IN_SCRIPTS.contains(&name) => true,
        "deepseek_search" | "deepseek_fetch" => super::deepseek::active().is_some(),
        "read" | "grep" | "glob" => tools.get("bash").is_none(),
        _ => crate::chrome::tools::is_tool(name),
    }
}

/// Describe only what exists in this session's filtered registry.
fn description(tools: &ToolRegistry) -> String {
    let has = |name| tools.get(name).is_some();
    let mut text = String::from(
        "Run JavaScript that calls your other tools, to do in one step what would take several: look things up in \
         parallel, use one result in the next call, repeat an edit over many files, or cut a large output down to the \
         part you need.",
    );
    if has("bash") {
        text.push_str(" For a single command call `bash` itself.");
    }
    text.push_str(
        "\n\nWhat comes back is what the script `print`s and the value of its last expression (awaited, also promises \
         inside an object or array), up to 36000 bytes, with up to 8 images and 4 PDFs its calls returned. Select what \
         you need rather than print whole results.\n\
         - Top-level `await` works, and top-level variables stay for later scripts: reuse them instead of reading again.\n\
         - Start independent calls together with `Promise.all`. A call that fails throws; catch it if the others should go on.\n\
         - Hooks and permissions apply to each call as to a direct one.\n\
         - No Node, file system or network: only the tools. `sleep(ms)` and `setTimeout` exist.\n\n```ts\n",
    );
    if has("bash") {
        text.push_str(
            "// Shell. ${values} become quoted arguments (an array several), so never build commands by concatenation.\n\
             // Throws on a nonzero exit unless .nothrow(). Also .text() .lines() .json() .timeout(ms).\n\
             $`git log -n ${count} -- ${path}`: Promise<{stdout: string, stderr: string, exitCode: number, ok: boolean}>\n",
        );
    }
    if has("grep") {
        text.push_str(
            "// Regex search of a file or directory: path:line:text lines with context, or \"No matches found\".\n\
             search(pattern: string, path = \".\", context = 2, limit = 80): Promise<string>\n",
        );
    }
    if has("read") {
        text.push_str(
            "// Numbered lines from a 1-based offset; views reads several, giving a failed one's error in its place.\n\
             view(path: string, offset = 1, limit = 200): Promise<string>\n\
             views(items: (string | [path: string, offset?: number, limit?: number])[]): Promise<string[]>\n",
        );
    }
    if has("glob") {
        text.push_str(
            "glob(pattern: string, path = \".\", limit = 100): Promise<string[]> // newest first\n",
        );
    }
    text.push_str("ALL_TOOLS: {name: string, signature: string, description: string, input_schema: object}[]\n");
    let (direct, hidden): (Vec<_>, Vec<_>) =
        tools.tools.values().partition(|t| offered(tools, t.name()));
    let mut omitted = 0;
    let mut declared = String::new();
    let (servers, built_in): (Vec<_>, Vec<_>) = hidden
        .into_iter()
        .partition(|t| t.name().starts_with("mcp__"));
    for group in [built_in, servers] {
        let mut room = MAX_SIGNATURES_BYTES;
        for tool in group {
            let line = format!(
                "  {}; // {}\n",
                signature::signature(tool.name(), &tool.input_schema(), tool.returns()),
                signature::summary(tool.description())
            );
            match room.checked_sub(line.len()) {
                Some(left) => {
                    room = left;
                    declared.push_str(&line);
                }
                None => omitted += 1,
            }
        }
    }
    if !declared.is_empty() {
        text.push_str(&format!("declare const tools: {{\n{declared}}}\n"));
    }
    text.push_str("```\n");
    if !direct.is_empty() {
        let names: Vec<String> = direct
            .iter()
            .map(|t| match t.returns() {
                "string" => t.name().to_string(),
                returns => format!("{} (gives {returns})", t.name()),
            })
            .collect();
        text.push_str(&format!(
            "`tools` also has, with the input of a direct call: {}.\n",
            names.join(", ")
        ));
    }
    if omitted > 0 {
        text.push_str(&format!(
            "{omitted} more tools are only listed in `ALL_TOOLS`: filter it by name or description, and print the \
             signature before the first call.\n"
        ));
    }
    if has("grep") && has("edit") {
        text.push_str(
            "\nExample, a rename with its check:\n```js\n\
             const files = await tools.grep({pattern: \"oldName\", path: \"src\"});\n\
             await Promise.all(files.map(path => tools.edit({path, old_string: \"oldName\", new_string: \"newName\", replace_all: true})));\n",
        );
        text.push_str(match has("bash") {
            true => "({files, check: $`cargo check`.nothrow()})\n```",
            false => "files\n```",
        });
    }
    text.trim_end().into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    code: String,
    /// For the user only.
    #[serde(default)]
    #[allow(dead_code)]
    description: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

pub struct CodeTool {
    /// The filtered registry minus the dispatcher itself.
    tools: ToolRegistry,
    read_only: bool,
    description: String,
    /// The context this tool's scripts share.
    session: Session,
}

impl CodeTool {
    /// The tool for the conversation (or subagent) whose tools are
    /// `registry`, with a context of its own. Build it again whenever those
    /// change, which [`ToolRegistry::retain`] and
    /// [`ToolRegistry::track_files`] do, or to start the context afresh
    /// ([`ToolRegistry::renew_code`]).
    pub fn new(registry: &ToolRegistry) -> Self {
        let mut tools = registry.clone();
        tools.tools.remove(NAME);
        tools
            .tools
            .retain(|name, _| !NOT_IN_SCRIPTS.contains(&name.as_str()));
        let mut description = description(&tools);
        let direct_only: Vec<&str> = NOT_IN_SCRIPTS
            .into_iter()
            .filter(|name| registry.get(name).is_some())
            .collect();
        if !direct_only.is_empty() {
            description.push_str(&format!(
                "\n\nNot for scripts, call directly: {}.",
                direct_only.join(", ")
            ));
        }
        let read_only = tools.tools.values().all(|t| t.read_only());
        let callable = tools.tools.values().map(|t| Callable {
            name: t.name().into(),
            description: t.description().into(),
            signature: signature::signature(t.name(), &t.input_schema(), t.returns()),
            schema: t.input_schema(),
        });
        let session = Session::new(callable.collect());
        Self {
            description,
            tools,
            read_only,
            session,
        }
    }
}

/// Sets the flag that stops the script when the call is dropped.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[async_trait]
impl Tool for CodeTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "The JavaScript to run."
                },
                "description": {"type": "string", "description": "A few words on what the script does, for the user (e.g. \"Find the callers of run_nested\")."},
                "timeout_ms": {"type": "integer", "description": "How long the script itself may execute, in milliseconds (default 120000, at most 600000). Time it waits for tool calls does not count, and calls it started are left to finish."}
            },
            "required": ["code"]
        })
    }

    /// Read-only when every tool it can call is, as for a read-only
    /// subagent.
    fn read_only(&self) -> bool {
        self.read_only
    }

    /// The calls it makes take their own guards: holding the workspace here
    /// would make them wait for this call forever.
    fn access(&self, _input: &Value) -> scheduling::Access {
        scheduling::Access::Concurrent
    }

    fn on_steer(&self) -> crate::runtime::OnSteer {
        crate::runtime::OnSteer::Cooperate
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: Input = parse_input!(input);
        let timeout_ms = input
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1, MAX_TIMEOUT_MS);
        let (call_tx, mut call_rx) = tokio::sync::mpsc::unbounded_channel();
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let (done_tx, mut done) = tokio::sync::oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let _stop_on_drop = StopOnDrop(stop.clone());
        self.session.run(Job {
            code: input.code,
            calls: call_tx,
            replies: reply_rx,
            stop: stop.clone(),
            timeout_ms,
            timed_out: timed_out.clone(),
            done: done_tx,
        });
        let mut reply_tx = Some(reply_tx);
        let mut running = FuturesUnordered::new();
        let mut stopped: Option<String> = None;
        let mut media = Media::default();
        let mut notes = String::new();
        // Changes made, in case the script fails with only some of them.
        let mut changes: Vec<String> = Vec::new();
        let mut unawaited = Vec::new();
        let mut steered = false;
        // Same-file order shared with the batch this code call runs in; calls
        // are claimed when the script submits them, in declaration order.
        let order = crate::runtime::file_order();
        let mut drain_deadline: Option<tokio::time::Instant> = None;
        let (printed, end) = loop {
            let deadline_at = drain_deadline;
            let deadline = async {
                match deadline_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(deadline);
            tokio::select! {
                biased;
                _ = crate::runtime::steering(), if !steered => {
                    // Stop JS (including timers and caught exceptions) without
                    // dropping already admitted writes. Their results are still
                    // collected while the script thread winds down (bounded).
                    steered = true;
                    stopped = Some("a new instruction arrived".into());
                    stop.store(true, Ordering::Relaxed);
                    reply_tx = None;
                    call_rx.close();
                    drain_deadline = Some(tokio::time::Instant::now() + STEER_STOP_GRACE);
                }
                ended = &mut done => {
                    break ended.unwrap_or_else(|_| (String::new(), End::Threw("the script's thread failed".into())));
                }
                Some(mut call) = call_rx.recv(), if !steered && running.len() < MAX_CONCURRENT_CALLS => {
                    self.tools.normalize_input(&call.name, &mut call.input);
                    let id = crate::agent::next_nested_id();
                    let files = self.tools.file_writes(&call.name, &call.input);
                    let claim = order.claim(&id, &call.name, &files);
                    running.push(Box::pin(nested_call(&self.tools, call, id, claim)));
                }
                Some(Returned { id, output, halted, change }) = running.next() => {
                    media.add(&output.images);
                    changes.extend(change);
                    if halted {
                        stopped = stopped.or_else(|| Some("a hook stopped the turn".into()));
                        stop.store(true, Ordering::Relaxed);
                        reply_tx = None;
                    }
                    if steered || reply_tx.is_none() {
                        // The script is no longer waiting for replies: keep the
                        // result of an already-started call for the model.
                        if let Some(note) = output.notes { notes.push_str(&note); }
                        unawaited.push((id, output.content, output.is_error));
                    } else if let Some(tx) = &reply_tx {
                        if let Some(note) = output.notes { notes.push_str(&note); }
                        let value = output.value.map(|v| *v);
                        let _ = tx.send(Reply { id, ok: !output.is_error, text: output.content, value });
                    }
                }
                _ = &mut deadline => {
                    // The script thread did not stop promptly; leave it to the
                    // engine's stop flag and drain the calls already started.
                    break (String::new(), End::Stopped);
                }
            }
        };
        if timed_out.load(Ordering::Relaxed) {
            stopped = Some(format!("it ran past its timeout of {timeout_ms} ms"));
        }
        // A script can end (return, throw, time out) while calls it started
        // are still running: they are left to finish and their results are
        // reported to the model, rather than cancelled because the script
        // that started them did not wait. The timeout bounds the script's
        // own execution, not its calls. A new instruction revokes calls the
        // script queued but did not start.
        if !steered {
            while let Ok(mut call) = call_rx.try_recv() {
                self.tools.normalize_input(&call.name, &mut call.input);
                let id = crate::agent::next_nested_id();
                let files = self.tools.file_writes(&call.name, &call.input);
                let claim = order.claim(&id, &call.name, &files);
                running.push(Box::pin(nested_call(&self.tools, call, id, claim)));
            }
        }
        while let Some(returned) = running.next().await {
            let Returned {
                id,
                output,
                halted,
                change,
            } = returned;
            media.add(&output.images);
            changes.extend(change);
            if let Some(note) = output.notes {
                notes.push_str(&note);
            }
            if halted {
                stopped.get_or_insert_with(|| "a hook stopped the turn".into());
                stop.store(true, Ordering::Relaxed);
            }
            unawaited.push((id, output.content, output.is_error));
        }
        drop(reply_tx);
        let mut output = finish(printed, end, stopped, media);
        if !unawaited.is_empty() {
            output.content.push_str(
                "\n\n(The script did not wait for these calls; they were left to finish and their results follow.)",
            );
            for (id, content, is_error) in unawaited {
                output.content.push_str(&format!(
                    "\n\n[call {id}{}]\n{content}",
                    if is_error { " failed" } else { "" }
                ));
            }
        }
        if output.is_error && !changes.is_empty() {
            output.content.push_str(
                "\n\nThese calls had already succeeded. Go on from there; do not repeat them:",
            );
            for change in changes.iter().take(MAX_CHANGES) {
                output.content.push_str(&format!("\n- {change}"));
            }
            if changes.len() > MAX_CHANGES {
                let more = changes.len() - MAX_CHANGES;
                output.content.push_str(&format!("\n- and {more} more"));
            }
        }
        output.content.push_str(&notes);
        output
    }
}

/// The changes a failed script made that it is told of, at most.
const MAX_CHANGES: usize = 30;

/// A call a script made that is done.
struct Returned {
    id: u64,
    output: ToolOutput,
    /// Whether a hook stopped the turn.
    halted: bool,
    /// What it was, if it succeeded and may have changed something.
    change: Option<String>,
}

/// Runs one call a script made, through the conversation so hooks,
/// permissions and tracking apply. `id` and `claim` were taken when the
/// script submitted the call, so same-file calls keep script order.
async fn nested_call(
    tools: &ToolRegistry,
    call: engine::Call,
    id: String,
    claim: crate::runtime::FileClaim,
) -> Returned {
    let what = changes_something(tools, &call.name, &call.input).then(|| {
        let input = &call.input;
        let on = ["path", "command", "description"]
            .iter()
            .find_map(|key| input[key].as_str());
        let on = on
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let short: String = on.chars().take(100).collect();
        let more = if short.len() < on.len() { "…" } else { "" };
        format!("{} {short}{more}", call.name)
            .trim_end()
            .to_string()
    });
    let (output, halted) = spill::whole(crate::agent::run_nested(
        tools, &call.name, call.input, id, claim,
    ))
    .await;
    Returned {
        id: call.id,
        change: what.filter(|_| !output.is_error),
        output,
        halted,
    }
}

fn changes_something(tools: &ToolRegistry, name: &str, input: &Value) -> bool {
    match input["command"].as_str() {
        Some(command) if name == "bash" => !super::bash::is_read_only_command(command),
        _ => tools.get(name).is_some_and(|t| !t.read_only()),
    }
}

/// The images and PDF documents the script's calls returned, as content
/// blocks, up to [`MAX_IMAGES`] and [`MAX_DOCUMENTS`], and how many more
/// there were.
#[derive(Default)]
struct Media {
    blocks: Vec<Value>,
    images: usize,
    documents: usize,
}

impl Media {
    fn add(&mut self, blocks: &[Value]) {
        for block in blocks {
            let (count, max) = match block["type"].as_str() {
                Some("image") => (&mut self.images, MAX_IMAGES),
                Some("document") => (&mut self.documents, MAX_DOCUMENTS),
                _ => continue,
            };
            *count += 1;
            if *count <= max {
                self.blocks.push(block.clone());
            }
        }
    }

    /// What the model is told of those left out.
    fn left_out(&self) -> Option<String> {
        let images = self.images.saturating_sub(MAX_IMAGES);
        let documents = self.documents.saturating_sub(MAX_DOCUMENTS);
        let what = match (images, documents) {
            (0, 0) => return None,
            (i, 0) => format!("{i} image(s)"),
            (0, d) => format!("{d} PDF document(s)"),
            (i, d) => format!("{i} image(s) and {d} PDF document(s)"),
        };
        Some(format!(
            "({what} the script's calls returned are not shown: a script brings back at most {MAX_IMAGES} images and \
             {MAX_DOCUMENTS} PDFs.)"
        ))
    }
}

/// The call's output: what the script printed, then how it failed if it
/// did, with the images and documents its calls returned.
fn finish(printed: String, end: End, stopped: Option<String>, media: Media) -> ToolOutput {
    let mut text = printed.trim_end().to_string();
    let failure = match end {
        End::Done => None,
        End::Threw(error) => Some(format!("The script failed: {error}")),
        End::Stopped => Some(format!(
            "The script was stopped: {}.",
            stopped.as_deref().unwrap_or("it was cancelled")
        )),
    };
    for note in failure.iter().cloned().chain(media.left_out()) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&note);
    }
    if text.is_empty() {
        text = match media.blocks.is_empty() {
            true => "(The script printed and returned nothing.)",
            false => "(The script printed and returned nothing; what its calls returned follows.)",
        }
        .into();
    }
    let text = spill::shorten(&text, MAX_OUTPUT_BYTES, NAME);
    let mut output = if failure.is_some() {
        ToolOutput::error(text)
    } else {
        ToolOutput::ok(text)
    };
    output.images = media.blocks;
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{BashTool, EditTool, FileTracker, GlobTool, GrepTool, ReadTool};

    fn registry(shell: bool) -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        tools.register(GrepTool);
        tools.register(GlobTool);
        tools.register(ReadTool::new(FileTracker::default()));
        if shell {
            tools.register(BashTool);
            tools.register(EditTool::new(FileTracker::default()));
        }
        tools
    }

    #[test]
    fn there_is_always_a_way_to_work_without_scripts() {
        let (with, without) = (registry(true), registry(false));
        assert!(offered(&with, "bash") && offered(&with, "edit"));
        assert!(!offered(&with, "read") && offered(&without, "read"));
    }

    #[test]
    fn the_description_declares_what_only_a_script_reaches() {
        let text = description(&registry(true));
        assert!(text.contains("  grep(input: {pattern: string, "), "{text}");
        assert!(
            text.contains("  glob(input: {pattern: string, ") && text.contains("Promise<string[]>")
        );
        assert!(!text.contains("  bash(input"), "{text}");
        assert!(text.len() < 5_000, "{}", text.len());
        let text = description(&registry(false));
        assert!(!text.contains("$`") && !text.contains("bash"), "{text}");
    }
}
