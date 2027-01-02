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

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, ToolOutput, ToolRegistry, parse_input, scheduling, spill};
use engine::{Callable, End, Job, Reply, Session};

pub const NAME: &str = "code";

/// The script's own execution time, not counting the time it waits for its
/// tool calls: those have their own timeouts.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
/// What the model gets back at most; the rest goes to a file.
const MAX_OUTPUT_BYTES: usize = 36_000;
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
        "advisor" | "ask_user_question" | "skill" | "tool_search" | "browser" => true,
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
    if has("read") && has("bash") {
        // Where the lookups are not offered directly, the model would
        // otherwise reach for `cat`, `head`, `grep` or `ls` in `bash`.
        text.push_str(
            "\n\nA file lookup that is not among your direct tools goes through a script here (`view`, `views`, \
             `search`, `glob`, or `tools.*`), never through `bash`: no `cat`, `head`, `tail`, `sed`, `grep`, `find` \
             or `ls` to read files.",
        );
    }
    text.push_str(
        "\n\nWhat comes back is what the script `print`s and the value of its last expression (awaited, also promises \
         inside an object or array), up to 36000 bytes, without automatic images or PDFs. To inspect media use showMedia instead of tools.NAME, e.g. await showMedia(\"read\",{path:\"plot.png\"}) or await showMedia(\"office\",{action:\"verify\",path,render:true}). Office verify defaults to structural checks. Visually inspect the final layout and recheck changed pages with action=render. Optional 1-based attachment indices, default all, up to 8 images and 4 PDFs. Select what \
         you need rather than print whole results. Call tools.NAME(args), never a bare NAME(args) for registered tools.\n\
         - Top-level `await` works, and top-level variables stay for later scripts: reuse them instead of reading again.\n\
         - Start independent calls together with `Promise.all`. Only $ commands support .nothrow(). search(), view() and tools.* return Promises. Use .catch() or Promise.allSettled() to handle independent failures.\n\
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
            "// tools.read({path}) returns a numbered string. Use {path, raw:true, meta:true} for clean .text and paging metadata. Use showMedia for images.\n\
             // view uses numbered lines (1-based). views returns errors in place.\n\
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
            "\nExample, rename across files:\n```js\n\
             const files = await tools.grep({pattern: \"oldName\", path: \"src\"});\n\
             await Promise.all(files.map(path => tools.edit({path, old_string: \"oldName\", new_string: \"newName\", replace_all: true})));\nfiles\n```",
        );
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

    fn drains_on_cancel(&self) -> bool {
        true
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
        let (call_tx, call_rx) = tokio::sync::mpsc::channel(crate::runtime::script::SCRIPT_BACKLOG);
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let (done_tx, done) = tokio::sync::oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        self.session.run(Job {
            code: input.code,
            calls: call_tx,
            replies: reply_rx,
            stop: stop.clone(),
            timeout_ms,
            timed_out: timed_out.clone(),
            done: done_tx,
        });
        let mut media = Media::default();
        let mut notes = String::new();
        let mut changes = Vec::new();
        let mut late = LateCalls::default();
        // Take each file claim on submission, before hooks can run out of order.
        let order = crate::runtime::file_order();
        let (end, interrupt) = crate::runtime::script::execute_script(
            call_rx,
            reply_tx,
            done,
            stop,
            |mut call| {
                self.tools.normalize_input(&call.name, &mut call.input);
                let id = crate::agent::next_nested_id();
                let files = self.tools.file_writes(&call.name, &call.input);
                let claim = order.claim(&id, &call.name, &files);
                Box::pin(nested_call(&self.tools, call, id, claim))
            },
            |Returned {
                 id,
                 name,
                 mut output,
                 selection,
                 halted,
                 change,
             },
             accepting| {
                media.collect(
                    &mut output,
                    selection.as_deref(),
                    name == super::office_author::NAME,
                );
                if let Some(note) = output.notes.as_deref() {
                    notes.push_str(note);
                }
                let reply = if accepting && !halted {
                    Some(Reply {
                        id,
                        ok: !output.is_error,
                        text: output.content,
                        value: output.value.map(|v| *v),
                    })
                } else {
                    late.record(id, change.as_deref().unwrap_or(&name), &output);
                    None
                };
                changes.extend(change);
                (reply, halted)
            },
        )
        .await;
        let mut stopped = interrupt.map(str::to_owned);
        if timed_out.load(Ordering::Relaxed) {
            stopped = Some(format!("it ran past its timeout of {timeout_ms} ms"));
        }
        let (printed, end) = end.unwrap_or_else(|| {
            (
                String::new(),
                if stopped.is_some() {
                    End::Stopped
                } else {
                    End::Threw("the script's thread failed".into())
                },
            )
        });
        finish(printed, end, stopped, media, changes, notes, late)
    }
}

/// Replies that could no longer reach JS. Never promote a tool body to
/// model output just because the script ended before its promise settled.
#[derive(Default)]
struct LateCalls {
    count: usize,
    failures: String,
    successes: String,
}

impl LateCalls {
    fn record(&mut self, id: u64, name: &str, output: &ToolOutput) {
        self.count += 1;
        let summary = if output.is_error {
            &mut self.failures
        } else {
            &mut self.successes
        };
        if summary.len() >= 4096 {
            return;
        }
        let status = if output.is_error {
            format!("failed: {}", super::truncate(&output.content, 512))
        } else {
            format!("succeeded ({} bytes omitted)", output.content.len())
        };
        summary.push_str(&format!("\n- [call {id}] {name}: {status}"));
    }
}

/// The changes a failed script made that it is told of, at most.
const MAX_CHANGES: usize = 30;

/// A call a script made that is done.
struct Returned {
    name: String,
    selection: Option<Vec<usize>>,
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
        name: call.name,
        id: call.id,
        selection: call.selection,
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
    hidden: usize,
    duplicates: usize,
}

impl Media {
    fn collect(&mut self, output: &mut ToolOutput, selection: Option<&[usize]>, office: bool) {
        let before = self.blocks.len();
        let prior_duplicates = self.duplicates;
        self.add(&output.images, selection);
        if !office {
            return;
        }
        let Some(value) = output.value.as_deref_mut() else {
            return;
        };
        let Some(generated) = value["preview_generated"].as_u64() else {
            return;
        };
        let original = serde_json::to_string_pretty(value).unwrap();
        let attached = self.blocks.len() - before;
        let omitted = generated.saturating_sub(attached as u64);
        // The Office result counts the child tool's images. The script
        // sees only those selected and admitted to its own attachment list.
        let duplicates = self.duplicates - prior_duplicates;
        value["preview_count"] = json!(attached);
        if value["previews"].is_number() {
            value["previews"] = json!(attached);
        }
        if value["render"]["previews"].is_number() {
            value["render"]["previews"] = json!(attached);
        }
        value["preview_attached"] = json!(attached);
        value["preview_omitted"] = json!(omitted);
        let mut notice = format!(
            "{generated} previews generated, {attached} attached to the script result, {omitted} omitted."
        );
        if duplicates > 0 {
            notice.push_str(&format!(
                " {duplicates} omitted previews already appear in this script result."
            ));
        }
        if omitted > duplicates as u64 {
            notice.push_str(
                " Use showMedia(\"office\", ...) with specific pages to inspect missing previews.",
            );
        }
        if value["preview_ephemeral"] == true {
            notice.push_str(" Temporary PNGs were removed. Pass output_dir to retain files.");
        }
        value["preview_notice"] = json!(notice);
        // Preserve any hook feedback surrounding the Office JSON.
        output.content =
            output
                .content
                .replacen(&original, &serde_json::to_string_pretty(value).unwrap(), 1);
    }

    fn add(&mut self, blocks: &[Value], selection: Option<&[usize]>) {
        for (index, block) in blocks.iter().enumerate() {
            if selection.is_some_and(|indices| !indices.contains(&(index + 1))) {
                self.hidden += 1;
                continue;
            }
            // Repeated selections must not consume slots needed by new pages.
            if self.blocks.contains(block) {
                self.duplicates += 1;
                continue;
            }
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
        let omitted = images + documents + self.hidden + self.duplicates;
        if omitted == 0 {
            return None;
        }
        let mut note = format!(
            "Media in script result: {} attached, {omitted} omitted ({} unselected, {} duplicates, {} over limit).",
            self.blocks.len(),
            self.hidden,
            self.duplicates,
            images + documents
        );
        if self.hidden > 0 {
            note.push_str(" Use showMedia instead of tools.NAME to include selected attachments.");
        }
        if images + documents > 0 {
            note.push_str(&format!(
                " Limit: {MAX_IMAGES} images and {MAX_DOCUMENTS} PDFs."
            ));
        }
        Some(note)
    }
}

/// Budget diagnostics first so a long print cannot hide a failure or a
/// completed write. Only the remaining space belongs to ordinary output.
fn finish(
    printed: String,
    end: End,
    stopped: Option<String>,
    media: Media,
    changes: Vec<String>,
    notes: String,
    late: LateCalls,
) -> ToolOutput {
    let failure = match end {
        End::Done => None,
        End::Threw(error) => Some(format!("The script failed: {error}")),
        End::Stopped => Some(format!(
            "The script was stopped: {}.",
            stopped.as_deref().unwrap_or("it was cancelled")
        )),
    };
    let mut diagnostics = failure
        .as_deref()
        .map(|error| spill::shorten_bounded(error, 10_000, NAME))
        .unwrap_or_default();
    if failure.is_some() && !changes.is_empty() {
        diagnostics.push_str(
            "\n\nThese calls had already succeeded. Go on from there; do not repeat them:",
        );
        for change in changes.iter().take(MAX_CHANGES) {
            diagnostics.push_str(&format!("\n- {change}"));
        }
        if changes.len() > MAX_CHANGES {
            let more = changes.len() - MAX_CHANGES;
            diagnostics.push_str(&format!("\n- and {more} more"));
        }
    }
    if let Some(note) = media.left_out() {
        diagnostics.push_str("\n\n");
        diagnostics.push_str(&note);
    }
    if !notes.is_empty() {
        diagnostics.push_str("\n\n");
        diagnostics.push_str(&spill::shorten_bounded(notes.trim_start(), 4000, NAME));
    }
    if late.count > 0 {
        diagnostics.push_str(&format!(
            "\n\nCalls without a JS reply ({} total):",
            late.count
        ));
        diagnostics.push_str(&super::truncate(&late.failures, 4096));
        diagnostics.push_str(&super::truncate(&late.successes, 4096));
    }
    let diagnostics =
        spill::shorten_bounded(diagnostics.trim_start(), MAX_OUTPUT_BYTES - 1024, NAME);
    let budget = MAX_OUTPUT_BYTES - diagnostics.len() - 2 * usize::from(!diagnostics.is_empty());
    let mut text = spill::shorten_bounded(printed.trim_end(), budget, NAME);
    if !diagnostics.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&diagnostics);
    }
    if text.is_empty() {
        text = match media.blocks.is_empty() {
            true => "(The script printed and returned nothing.)",
            false => "(The script printed and returned nothing; what its calls returned follows.)",
        }
        .into();
    }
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
    fn diagnostics_survive_large_print_and_late_results() {
        let mut late = LateCalls::default();
        late.record(1, "grep", &ToolOutput::ok("private_payload".repeat(40_000)));
        late.record(
            2,
            "read",
            &ToolOutput::error(format!("denied {}", "界".repeat(50_000))),
        );
        let out = finish(
            "文".repeat(100_000),
            End::Threw("TypeError: not a function".into()),
            None,
            Media::default(),
            vec!["write a.txt".into()],
            "\nimportant note".into(),
            late,
        );
        assert!(out.is_error);
        assert!(out.content.len() <= MAX_OUTPUT_BYTES);
        for expected in [
            "TypeError",
            "write a.txt",
            "important note",
            "grep: succeeded",
            "read: failed: denied",
            "bytes left out",
        ] {
            assert!(out.content.contains(expected), "{expected}");
        }
        assert!(!out.content.contains("private_payload"));
    }

    #[tokio::test]
    async fn png_read_reaches_script_output() {
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plot.png");
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=";
        std::fs::write(
            &path,
            base64::engine::general_purpose::STANDARD
                .decode(png)
                .unwrap(),
        )
        .unwrap();
        let read = ReadTool::new(FileTracker::default())
            .run(serde_json::json!({"path":path}))
            .await;
        let mut media = Media::default();
        media.add(&read.images, Some(&[]));
        assert!(media.blocks.is_empty());
        media.add(
            &[json!({"type":"image"}), read.images[0].clone()],
            Some(&[2]),
        );
        let output = finish(
            String::new(),
            End::Done,
            None,
            media,
            vec![],
            String::new(),
            LateCalls::default(),
        );
        assert_eq!(output.images[0]["source"]["data"], png);
    }

    #[test]
    fn office_counts_follow_selection_duplicates_and_script_limits() {
        let image = |n: usize| json!({"type":"image","source":{"data":n.to_string()}});
        let preview = || {
            let v = json!({"preview_generated":3,"preview_ephemeral":true,"render":{"previews":3}});
            let mut out = ToolOutput::ok(serde_json::to_string_pretty(&v).unwrap()).with_value(v);
            out.images = vec![image(1), image(2), image(3)];
            out
        };
        let mut media = Media::default();
        for (selection, expected) in [(Some(vec![]), 0), (Some(vec![1, 3]), 2), (None, 1)] {
            let mut out = preview();
            media.collect(&mut out, selection.as_deref(), true);
            let v = out.value.unwrap();
            assert_eq!(v["preview_attached"], expected);
            assert_eq!(v["preview_count"], expected);
            assert_eq!(v["render"]["previews"], expected);
            assert_eq!(v["preview_omitted"], 3 - expected);
            assert_eq!(serde_json::from_str::<Value>(&out.content).unwrap(), *v);
            assert!(out.content.contains("output_dir"));
        }
        assert_eq!(media.blocks.len(), 3);
        let mut full = Media::default();
        full.add(&(10..10 + MAX_IMAGES).map(image).collect::<Vec<_>>(), None);
        let mut out = preview();
        full.collect(&mut out, None, true);
        assert_eq!(out.value.unwrap()["preview_attached"], 0);
        assert!(full.left_out().unwrap().contains("3 over limit"));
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
