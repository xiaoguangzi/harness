//! Running the tool calls of one response: PreToolUse hooks see them all
//! first, then they run concurrently, each once the permissions let it, and
//! PostToolUse hooks see each result as it comes.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{StreamExt, future::join_all, stream::FuturesUnordered};
use serde_json::{Value, json};

use super::{Agent, Observer, show_notices};
use crate::extensions::hooks::{self, Event, Hooks, Outcome};
use crate::security::permissions::{self, Decision, Permissions, Request};
use crate::tools::{ToolOutput, ToolRegistry};

/// Count work inside scripts as well as top-level calls. These are hints
/// for the next model request only, never permission or execution rules.
#[derive(Default)]
pub(super) struct Activity {
    pub read_cache_hits: usize,
    pub batch_reuses: usize,
    pub read_cache_misses: usize,
    pub lookups: usize,
    pub changed: bool,
    pub other: bool,
}

impl Activity {
    fn observe(&mut self, name: &str, input: &Value) {
        match name {
            "code" => {}
            "read" | "grep" | "glob" | "deepseek_search" | "deepseek_fetch" | "web_fetch" => {
                self.lookups += 1
            }
            "bash" => {
                if let Some(cmd) = input["command"].as_str() {
                    if crate::tools::bash::inspects_files(cmd).is_some() {
                        self.lookups += 1;
                    } else if crate::security::shell::commands(cmd).is_some_and(|parts| {
                        !parts.is_empty()
                            && parts
                                .iter()
                                .all(|p| crate::security::shell::reads_only(p, false, &|_| false))
                    }) {
                        self.lookups += 1;
                    } else {
                        self.other = true;
                    }
                } else {
                    self.other = true;
                }
            }
            _ => self.other = true,
        }
    }

    fn record(&mut self, name: &str, input: &Value, output: &ToolOutput) {
        self.observe(name, input);
        self.changed |= output.change.is_some();
    }
}

/// What came of one call: its output, and what the hooks before and after
/// it said (none ran after a call that did not run).
struct Ran {
    output: ToolOutput,
    check: Outcome,
    post: Option<Outcome>,
}

impl Ran {
    /// A call that did not run, with `output` saying why.
    fn refused(output: ToolOutput, check: Outcome) -> Self {
        Self {
            output,
            check,
            post: None,
        }
    }
}

impl Agent {
    /// Runs `calls`, the `tool_use` blocks of one response, showing each
    /// result as it finishes. Returns the content of the user message that
    /// answers them, every result in call order, and whether a hook stopped
    /// the turn. A call whose streamed input was not valid JSON (in
    /// `invalid`) is not run; the model gets the raw text back to retry.
    pub(super) async fn run_calls(
        &self,
        calls: &[Value],
        invalid: &HashMap<String, String>,
        observer: &mut dyn Observer,
    ) -> (Vec<Value>, bool, Activity) {
        let mut activity = Activity::default();
        // Hooks, permission rules and the tools see the parameters under the
        // tool's own names, whatever names the model gave them.
        let calls: Vec<Value> = calls
            .iter()
            .cloned()
            .map(|mut t| {
                let name = t["name"].as_str().unwrap_or("").to_string();
                self.tools.normalize_input(&name, &mut t["input"]);
                t
            })
            .collect();
        let calls = calls.as_slice();
        // Left over from a round interrupted and not repaired: not this one's.
        self.finished.lock().unwrap().clear();
        // PreToolUse hooks see every call first; they may refuse one or
        // change its input.
        let model = self.client.spec();
        let mut checks = join_all(calls.iter().map(|t| async {
            let id = t["id"].as_str().unwrap_or("");
            if invalid.contains_key(id) {
                return Outcome::default();
            }
            self.hooks
                .pre_tool_use(t["name"].as_str().unwrap_or(""), id, &t["input"], model)
                .await
        }))
        .await;
        let mut started_at: Vec<Instant> = Vec::with_capacity(calls.len());
        for (t, check) in calls.iter().zip(&mut checks) {
            // Hooks written for Claude Code may give its names too.
            if let Some(input) = &mut check.updated_input {
                self.tools
                    .normalize_input(t["name"].as_str().unwrap_or(""), input);
            }
            let input = check.updated_input.as_ref().unwrap_or(&t["input"]);
            started_at.push(Instant::now());
            observer.on_tool_call_timed(
                t["id"].as_str().unwrap_or(""),
                t["name"].as_str().unwrap_or(""),
                input,
                crate::protocol::unix_now(),
            );
            show_notices(check, observer);
        }
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
        // The calls `code` scripts make, to show as they run.
        let (shown_tx, mut shown_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut running: FuturesUnordered<_> = calls
            .iter()
            .zip(checks)
            .enumerate()
            .map(|(i, (call, check))| {
                let id = call["id"].as_str().unwrap_or("").to_string();
                let run = self.run_call(call, check, invalid, shown_tx.clone());
                let run = crate::tools::progress::scope(id, progress_tx.clone(), run);
                async move { (i, run.await) }
            })
            .collect();
        drop((progress_tx, shown_tx));
        let mut ran: Vec<Option<Ran>> = (0..calls.len()).map(|_| None).collect();
        let mut waiting = BTreeMap::new();
        let mut progress_open = true;
        while !running.is_empty() {
            tokio::select! {
                biased;
                Some(nested) = shown_rx.recv() => nested.handle(self, observer, &mut activity),
                event = progress_rx.recv(), if progress_open => match event {
                    Some((id, tasks)) => {
                        if tasks.is_empty() { waiting.remove(&id); } else { waiting.insert(id, tasks); }
                        let tasks: Vec<String> = waiting.values().flatten().cloned().collect();
                        observer.on_waiting(&tasks);
                    }
                    None => progress_open = false,
                },
                Some((i, done)) = running.next() => {
                    // What a `code` script's calls sent before it ended (in
                    // this same poll, maybe) goes first.
                    while let Ok(nested) = shown_rx.try_recv() {
                        nested.handle(self, observer, &mut activity);
                    }
                    let t = &calls[i];
                    observer.on_tool_result_timed(
                        t["id"].as_str().unwrap_or(""),
                        t["name"].as_str().unwrap_or(""),
                        &done.output,
                        crate::protocol::unix_now(),
                        started_at[i].elapsed(),
                    );
                    if let Some(post) = &done.post { show_notices(post, observer); }
                    // Kept for an interrupt before the round ends.
                    let id = t["id"].as_str().unwrap_or("").to_string();
                    self.finished.lock().unwrap().insert(id, tool_result(t, &done.output));
                    ran[i] = Some(done);
                }
            }
        }
        while let Ok(nested) = shown_rx.try_recv() {
            nested.handle(self, observer, &mut activity);
        }
        observer.on_waiting(&[]);
        self.subagents.set_fork_base(None);

        let mut results = Vec::with_capacity(ran.len());
        let mut halt = None;
        let mut batch = self.hooks.has(Event::PostToolBatch).then(Vec::new);
        for (t, done) in calls.iter().zip(ran) {
            let Ran {
                output,
                check,
                post,
            } = done.unwrap();
            activity.record(
                t["name"].as_str().unwrap_or(""),
                check.updated_input.as_ref().unwrap_or(&t["input"]),
                &output,
            );
            halt = halt.or(check.halt).or(post.and_then(|p| p.halt));
            let result = tool_result(t, &output);
            if let Some(calls) = &mut batch {
                let name = t["name"].as_str().unwrap_or_default();
                calls.push(json!({
                    "tool_name": hooks::hook_tool_name(name), "tool_use_id": t["id"],
                    "tool_input": hooks::input_for_hook(name, check.updated_input.as_ref().unwrap_or(&t["input"])),
                    "tool_response": result["content"], "is_error": output.is_error,
                }));
            }
            results.push(result);
        }
        if let Some(batch) = batch {
            let outcome = self
                .hooks
                .run(
                    Event::PostToolBatch,
                    &[],
                    json!({"tool_calls": batch}),
                    model,
                )
                .await;
            show_notices(&outcome, observer);
            halt = halt.or(outcome.halt);
            for text in outcome.context {
                results.push(
                    json!({"type": "text", "text": hooks::feedback(Event::PostToolBatch, &text)}),
                );
            }
        }
        // A hook said to stop (`continue: false`): the turn ends here.
        let Some(reason) = halt else {
            return (results, false, activity);
        };
        let reason = if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        };
        observer.on_hook(&format!("A hook stopped the turn{reason}"));
        results.push(json!({"type": "text", "text": format!("[Stopped by a hook{reason}]")}));
        (results, true, activity)
    }

    /// What `fork_session` forks for this conversation: its saved session
    /// and completed history (not the turn being answered).
    fn fork_source(&self) -> Option<crate::tools::fork::Source> {
        let autosave = self.autosave.as_ref()?;
        let mut meta = autosave.meta();
        meta.model = self.client.spec().to_string();
        let end = self
            .turn_start
            .unwrap_or(self.messages.len())
            .min(self.messages.len());
        Some(crate::tools::fork::Source {
            store: autosave.store(),
            meta,
            messages: self.messages[..end].to_vec(),
        })
    }

    /// Runs `call` unless its streamed input was not valid JSON, its
    /// PreToolUse hooks (`check`) or the permissions refuse it.
    /// The calls a `code` script makes go to `shown`.
    async fn run_call(
        &self,
        call: &Value,
        check: Outcome,
        invalid: &HashMap<String, String>,
        shown: Shown,
    ) -> Ran {
        let (id, name) = (
            call["id"].as_str().unwrap_or(""),
            call["name"].as_str().unwrap_or(""),
        );
        if let Some(raw) = invalid.get(id) {
            return Ran::refused(
                ToolOutput::error(json!({"INVALID_JSON": raw}).to_string()),
                check,
            );
        }
        let (tools, hooks, permissions, model) = (
            &self.tools,
            &self.hooks,
            &self.permissions,
            self.client.spec(),
        );
        let caller = Caller {
            tools,
            hooks,
            permissions,
            model,
            shown,
        };
        caller.run(id, name, &call["input"], check).await
    }
}

/// Where the calls a `code` script makes are sent to be shown.
type Shown = tokio::sync::mpsc::UnboundedSender<NestedEvent>;

/// A call a `code` script made, for the frontend: it started, a hook has a
/// notice about it, or it ended.
enum NestedEvent {
    // Only copy history when a permitted call actually needs a fork.
    SessionSource(tokio::sync::oneshot::Sender<Option<crate::tools::fork::Source>>),
    AgentBase(tokio::sync::oneshot::Sender<()>),
    Call {
        parent: String,
        id: String,
        name: String,
        input: Value,
        at: u64,
    },
    Notices(Vec<String>),
    Result {
        parent: String,
        id: String,
        name: String,
        output: ToolOutput,
        at: u64,
        duration: Duration,
    },
}

impl NestedEvent {
    fn handle(self, agent: &Agent, observer: &mut dyn Observer, activity: &mut Activity) {
        match self {
            Self::SessionSource(tx) => {
                let _ = tx.send(agent.fork_source());
            }
            Self::AgentBase(tx) => {
                agent
                    .subagents
                    .set_fork_base(Some(crate::subagent::ForkBase {
                        system: agent.system.to_string(),
                        tools: agent.tools.clone(),
                        messages: agent.messages.clone(),
                    }));
                let _ = tx.send(());
            }
            Self::Call {
                parent,
                id,
                name,
                input,
                at,
            } => {
                activity.observe(&name, &input);
                observer.on_tool_call_nested(&parent, &id, &name, &input, at);
            }
            Self::Notices(notices) => notices.iter().for_each(|n| observer.on_hook(n)),
            Self::Result {
                parent,
                id,
                name,
                output,
                at,
                duration,
            } => {
                activity.changed |= output.change.is_some();
                observer.on_tool_result_nested(&parent, &id, &name, &output, at, duration);
            }
        }
    }
}

/// What a call runs with: the conversation's tools, hooks, permissions and
/// model, and where the calls of a `code` script it runs are shown.
struct Caller<'a> {
    tools: &'a ToolRegistry,
    hooks: &'a Hooks,
    permissions: &'a Arc<Permissions>,
    model: &'a str,
    shown: Shown,
}

impl Caller<'_> {
    /// Runs the call `id` of `name` with `input` unless its PreToolUse hooks
    /// (`check`) or the permissions refuse it, then its PostToolUse hooks,
    /// whose feedback goes after its output.
    async fn run(&self, id: &str, name: &str, input: &Value, check: Outcome) -> Ran {
        if let Some(reason) = &check.block {
            let text = hooks::feedback(
                Event::PreToolUse,
                &format!("The call was blocked: {reason}"),
            );
            return Ran::refused(ToolOutput::error(text), check);
        }
        if check.halt.is_some() {
            return Ran::refused(
                ToolOutput::error("The call was not run: a hook stopped the turn"),
                check,
            );
        }
        let input = check.updated_input.clone().unwrap_or_else(|| input.clone());
        if let Err(reason) = self.permitted(name, &input, &check).await {
            if self.hooks.has(Event::PermissionDenied) {
                let fields = json!({"tool_name": hooks::hook_tool_name(name), "tool_use_id": id,
                    "tool_input": hooks::input_for_hook(name, &input), "reason": reason});
                self.hooks
                    .run(
                        Event::PermissionDenied,
                        &self.hooks.names(name),
                        fields,
                        self.model,
                    )
                    .await;
            }
            return Ran::refused(ToolOutput::error(reason), check);
        }
        // The calls a `code` script makes run as this conversation's.
        let halted = Arc::new(Mutex::new(None));
        let nested = Nested {
            can_read: self.tools.get("read").is_some(),
            hooks: self.hooks.clone(),
            permissions: self.permissions.clone(),
            model: self.model.to_string(),
            halted: halted.clone(),
            shown: self.shown.clone(),
            parent: id.to_string(),
        };
        let label = self.hooks.subagent_label();
        let session = self.hooks.session_id();
        // Every top-level call runs under `NESTED` too, so an exact `edit`
        // can verify its precondition against the current file (see
        // `may_read_for_edit`).
        let source = if name == crate::tools::fork::NAME {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = self.shown.send(NestedEvent::SessionSource(tx));
            rx.await.ok().flatten().map(Arc::new)
        } else {
            None
        };
        if crate::subagent::needs_fork_base(name, &input) {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = self.shown.send(NestedEvent::AgentBase(tx));
            let _ = rx.await;
        }
        let run = crate::chrome::scope(&session, self.tools.run(name, input.clone()));
        let run = crate::tools::fork::scope(source, run);
        let run = permissions::scope(self.permissions.clone(), label.clone(), run);
        let mut output = crate::tools::question::scope(
            self.permissions.asker(),
            label,
            NESTED.scope(nested, run),
        )
        .await;
        let mut post = self
            .hooks
            .post_tool_use(name, id, &input, &output, self.model)
            .await;
        if let Some(reason) = halted.lock().unwrap().take() {
            post.halt = post.halt.or(Some(reason));
        }
        let event = if output.is_error {
            Event::PostToolUseFailure
        } else {
            Event::PostToolUse
        };
        if let Some(text) = &post.updated_output {
            output.content = text.clone();
            output.value = None;
            output.notes = None;
        }
        let added = check
            .context
            .iter()
            .map(|c| hooks::feedback(Event::PreToolUse, c));
        let added = added.chain(
            post.block
                .iter()
                .chain(&post.context)
                .map(|c| hooks::feedback(event, c)),
        );
        for text in added {
            // A script gets the text, with what the hooks added to it.
            output.value = None;
            output.content.truncate(output.content.trim_end().len());
            output.content.push_str(&format!("\n\n{text}"));
        }
        Ran {
            output,
            check,
            post: Some(post),
        }
    }

    /// Whether the call of `name` with `input` may run: what the permission
    /// rules and mode say, after PreToolUse hooks (`check`), and if they say
    /// to ask, PermissionRequest hooks or the user. `Err` is what the model
    /// is told when it does not run.
    async fn permitted(&self, name: &str, input: &Value, check: &Outcome) -> Result<(), String> {
        let tool = self.tools.get(name).map(|t| t.as_ref());
        let reason = match self
            .permissions
            .decide(name, tool, input, check.permission.as_ref())
        {
            Decision::Allow => return Ok(()),
            Decision::Deny(reason) => return Err(reason),
            Decision::Ask(reason) => reason,
        };
        let suggestions = self.permissions.suggestions(name, input);
        let hooked = self
            .hooks
            .permission_request(name, input, &suggestions, self.model)
            .await;
        if let Some(reason) = hooked.block {
            return Err(format!(
                "A PermissionRequest hook denied this call: {reason}"
            ));
        }
        if hooked.permission == Some(permissions::HookDecision::Allow) {
            return Ok(());
        }
        let agent = self.hooks.subagent_label();
        let request = Request {
            tool: name.to_string(),
            input: input.clone(),
            reason,
            suggestions,
            agent,
        };
        self.permissions.ask(request).await
    }
}

/// The result block for `call`, the model's, with `output`.
fn tool_result(call: &Value, output: &ToolOutput) -> Value {
    json!({"type": "tool_result", "tool_use_id": call["id"], "content": output.to_result_content(), "is_error": output.is_error})
}

/// The conversation a tool's call runs for (top-level or made by a `code`
/// script), where one of their hooks says to stop the turn, and where they
/// are shown.
#[derive(Clone)]
struct Nested {
    can_read: bool,
    hooks: Hooks,
    permissions: Arc<Permissions>,
    model: String,
    halted: Arc<Mutex<Option<String>>>,
    shown: Shown,
    /// The top-level call this one runs inside, for sub-call events.
    parent: String,
}

tokio::task_local! {
    static NESTED: Nested;
}

/// An exact edit can check a snippet against the file itself only when
/// the equivalent Read needs no permission or hook handling. This applies
/// to top-level calls and `code` script calls in a conversation alike, as
/// `Caller::run` scopes every call with `NESTED`. Outside a conversation,
/// with a `read` hook or rule, or when in doubt, require a normal Read.
pub(crate) fn may_read_for_edit(path: &std::path::Path) -> bool {
    NESTED
        .try_with(|n| {
            if !n.can_read
                || n.hooks.has_for(Event::PreToolUse, "read")
                || n.hooks.has_for(Event::PostToolUse, "read")
            {
                return false;
            }
            let Ok(real) = path.canonicalize() else {
                return false;
            };
            let read = crate::tools::ReadTool::new(Default::default());
            [path, real.as_path()].into_iter().all(|p| {
                n.permissions
                    .decide("read", Some(&read), &json!({"path": p}), None)
                    == Decision::Allow
            })
        })
        .unwrap_or(false)
}

/// Runs a call of `name` with `input` that a `code` script made, from
/// `tools` (what the script may call), as a call the model made directly
/// would run: input normalized, PreToolUse hooks, permissions (asking if
/// they say to), PostToolUse hooks. The frontend shows it as it would that
/// call, under an id of its own. Returns its output, and whether a hook
/// stopped the turn, which then stops once the `code` call returns.
/// Refuse calls outside a conversation so hooks and permissions always apply.
pub(crate) async fn run_nested(
    tools: &ToolRegistry,
    name: &str,
    mut input: Value,
) -> (ToolOutput, bool) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    tools.normalize_input(name, &mut input);
    if tools.get(name).is_none() {
        return (ToolOutput::error(format!("Unknown tool: {name}")), false);
    }
    let Ok(nested) = NESTED.try_with(Clone::clone) else {
        return (
            ToolOutput::error("This call has no conversation to run in (internal error)"),
            false,
        );
    };
    let id = format!("code_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let mut check = nested
        .hooks
        .pre_tool_use(name, &id, &input, &nested.model)
        .await;
    if let Some(updated) = &mut check.updated_input {
        tools.normalize_input(name, updated);
    }
    let shown = check.updated_input.clone().unwrap_or_else(|| input.clone());
    let started = Instant::now();
    let parent = nested.parent.clone();
    let _ = nested.shown.send(NestedEvent::Call {
        parent: parent.clone(),
        id: id.clone(),
        name: name.to_string(),
        input: shown,
        at: crate::protocol::unix_now(),
    });
    let _ = nested
        .shown
        .send(NestedEvent::Notices(check.notices.clone()));
    let mut unfinished = Unfinished(Some((
        nested.shown.clone(),
        parent.clone(),
        id.clone(),
        name.to_string(),
        started,
    )));
    let (hooks, permissions, model) = (&nested.hooks, &nested.permissions, nested.model.as_str());
    let caller = Caller {
        tools,
        hooks,
        permissions,
        model,
        shown: nested.shown.clone(),
    };
    let Ran {
        output,
        check,
        post,
    } = caller.run(&id, name, &input, check).await;
    unfinished.0 = None;
    let result = NestedEvent::Result {
        parent,
        id,
        name: name.to_string(),
        output: output.clone(),
        at: crate::protocol::unix_now(),
        duration: started.elapsed(),
    };
    let _ = nested.shown.send(result);
    if let Some(post) = &post {
        let _ = nested
            .shown
            .send(NestedEvent::Notices(post.notices.clone()));
    }
    let Some(reason) = check.halt.or(post.and_then(|p| p.halt)) else {
        return (output, false);
    };
    *nested.halted.lock().unwrap() = Some(reason);
    (output, true)
}

/// A call under way that is dropped before it finishes (the turn was
/// interrupted or cancelled): it is shown as cancelled.
struct Unfinished(Option<(Shown, String, String, String, Instant)>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some((shown, parent, id, name, started)) = self.0.take() {
            let output = ToolOutput::error(
                "Cancelled: the call was interrupted before it finished. Retry it if it is still needed.",
            );
            let _ = shown.send(NestedEvent::Result {
                parent,
                id,
                name,
                output,
                at: crate::protocol::unix_now(),
                duration: started.elapsed(),
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::hooks::{self, Hooks};
    use crate::security::permissions::{Config, Permissions};
    use crate::tools::{EditTool, FileTracker, ReadTool};
    use std::collections::BTreeMap;

    fn nested(permissions: Arc<Permissions>, hooks: Hooks) -> Nested {
        let (shown, _shown_rx) = tokio::sync::mpsc::unbounded_channel();
        Nested {
            can_read: true,
            hooks,
            permissions,
            model: "test".into(),
            halted: Arc::new(Mutex::new(None)),
            shown,
            parent: "test".into(),
        }
    }

    fn tools(files: FileTracker) -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        tools.register(ReadTool::new(files.clone()));
        tools.register(EditTool::new(files));
        tools
    }

    fn default_permissions() -> Arc<Permissions> {
        Arc::new(Permissions::with_config(Arc::new(Config::default())))
    }

    fn empty_hooks() -> Hooks {
        Hooks::with_config(Arc::new(BTreeMap::new()))
    }

    fn edit(path: &std::path::Path, old_string: &str, new_string: &str) -> Value {
        json!({
            "path": path.to_string_lossy(),
            "old_string": old_string,
            "new_string": new_string,
        })
    }

    async fn run_under(nested: Nested, tools: &ToolRegistry, input: Value) -> ToolOutput {
        NESTED.scope(nested, tools.run("edit", input)).await
    }

    #[tokio::test]
    async fn top_level_exact_edit_needs_no_prior_read_when_nested_scope_allows_it() {
        // A top-level call is scoped with NESTED by Caller::run (as a code
        // script call is): an exact non-whitespace edit verifies itself.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        tokio::fs::write(&path, "alpha\nbeta\n").await.unwrap();
        let tools = tools(FileTracker::default());
        let output = run_under(
            nested(default_permissions(), empty_hooks()),
            &tools,
            edit(&path, "alpha", "gamma"),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "gamma\nbeta\n"
        );
    }

    #[tokio::test]
    async fn exact_edit_still_requires_read_when_permissions_or_hooks_apply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        tokio::fs::write(&path, "alpha\nbeta\n").await.unwrap();
        let tools = tools(FileTracker::default());

        // A deny rule for Read means the exact edit cannot verify by
        // reading the file on the model's behalf.
        let deny_config: Config = serde_json::from_value(json!({"deny": ["Read"]})).unwrap();
        let deny = Arc::new(Permissions::with_config(Arc::new(deny_config)));
        let output = run_under(
            nested(deny, empty_hooks()),
            &tools,
            edit(&path, "alpha", "gamma"),
        )
        .await;
        assert!(output.is_error, "{}", output.content);
        assert!(
            output.content.contains("has not been read"),
            "{}",
            output.content
        );
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "alpha\nbeta\n"
        );

        // A PreToolUse hook matching Read also disables the shortcut.
        let hook_config: hooks::Config = serde_json::from_value(json!({
            "PreToolUse": [{
                "matcher": "Read",
                "hooks": [{"type": "command", "command": "true"}]
            }]
        }))
        .unwrap();
        let hooks = Hooks::with_config(Arc::new(hook_config));
        let output = run_under(
            nested(default_permissions(), hooks),
            &tools,
            edit(&path, "alpha", "gamma"),
        )
        .await;
        assert!(output.is_error, "{}", output.content);
        assert!(
            output.content.contains("has not been read"),
            "{}",
            output.content
        );
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "alpha\nbeta\n"
        );
    }

    #[tokio::test]
    async fn whitespace_only_exact_edit_still_requires_prior_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        tokio::fs::write(&path, "alpha\n\nbeta\n").await.unwrap();
        let tools = tools(FileTracker::default());
        let output = run_under(
            nested(default_permissions(), empty_hooks()),
            &tools,
            edit(&path, "\n\n", "\n"),
        )
        .await;
        assert!(output.is_error, "{}", output.content);
        assert!(
            output.content.contains("has not been read"),
            "{}",
            output.content
        );
        assert!(
            output.content.contains("whitespace-only"),
            "{}",
            output.content
        );
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "alpha\n\nbeta\n"
        );
    }

    #[tokio::test]
    async fn top_level_caller_run_allows_exact_edit_without_prior_read() {
        // The direct path a top-level tool_use takes: Caller::run scopes
        // NESTED around self.tools.run, so an exact edit verifies itself.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        tokio::fs::write(&path, "alpha\nbeta\n").await.unwrap();
        let tools = tools(FileTracker::default());
        let hooks = empty_hooks();
        let permissions = default_permissions();
        let (shown, _shown_rx) = tokio::sync::mpsc::unbounded_channel();
        let caller = Caller {
            tools: &tools,
            hooks: &hooks,
            permissions: &permissions,
            model: "test",
            shown,
        };
        let ran = caller
            .run(
                "call_1",
                "edit",
                &edit(&path, "alpha", "gamma"),
                Outcome::default(),
            )
            .await;
        assert!(!ran.output.is_error, "{}", ran.output.content);
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "gamma\nbeta\n"
        );
    }

    #[test]
    fn may_read_for_edit_is_false_outside_a_call_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        assert!(!may_read_for_edit(&path));
    }
}
