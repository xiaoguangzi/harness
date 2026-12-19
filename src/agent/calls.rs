//! Running the tool calls of one response: PreToolUse hooks see them all
//! first, then they run concurrently, each once the permissions let it, and
//! PostToolUse hooks see each result as it comes.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::{StreamExt, future::join_all, stream::FuturesUnordered};
use serde_json::{Value, json};

use super::{Agent, Observer, show_notices};
use crate::extensions::hooks::{self, Event, Hooks, Outcome};
use crate::security::permissions::{self, Decision, Permissions, Request};
use crate::tools::{ToolOutput, ToolRegistry};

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
        Self { output, check, post: None }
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
    ) -> (Vec<Value>, bool) {
        // Hooks, permission rules and the tools see the parameters under the
        // tool's own names, whatever names the model gave them.
        let calls: Vec<Value> = calls.iter().cloned().map(|mut t| {
            let name = t["name"].as_str().unwrap_or("").to_string();
            self.tools.normalize_input(&name, &mut t["input"]);
            t
        }).collect();
        let calls = calls.as_slice();
        // Left over from a round interrupted and not repaired: not this one's.
        self.finished.lock().unwrap().clear();
        // `fork_session` copies the completed history before the running
        // turn, so it cannot include this response's half-finished calls.
        let fork = calls
            .iter()
            .any(|t| t["name"] == crate::tools::fork::NAME)
            .then(|| self.fork_source())
            .flatten()
            .map(Arc::new);
        // A fork starts from the conversation as it is now.
        let forks = calls.iter().any(|t| t["name"] == "agent" && t["input"]["agent_type"] == crate::subagent::FORK);
        if forks {
            let (system, tools, messages) = (self.system.clone(), self.tools.clone(), self.messages.clone());
            self.subagents.set_fork_base(Some(crate::subagent::ForkBase { system, tools, messages }));
        }
        // PreToolUse hooks see every call first; they may refuse one or
        // change its input.
        let model = self.client.spec();
        let mut checks = join_all(calls.iter().map(|t| async {
            let id = t["id"].as_str().unwrap_or("");
            if invalid.contains_key(id) {
                return Outcome::default();
            }
            self.hooks.pre_tool_use(t["name"].as_str().unwrap_or(""), id, &t["input"], model).await
        }))
        .await;
        for (t, check) in calls.iter().zip(&mut checks) {
            // Hooks written for Claude Code may give its names too.
            if let Some(input) = &mut check.updated_input {
                self.tools.normalize_input(t["name"].as_str().unwrap_or(""), input);
            }
            let input = check.updated_input.as_ref().unwrap_or(&t["input"]);
            observer.on_tool_call_id(t["id"].as_str().unwrap_or(""), t["name"].as_str().unwrap_or(""), input);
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
                let run = crate::tools::fork::scope(fork.clone(), run);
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
                Some(nested) = shown_rx.recv() => nested.show(observer),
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
                        nested.show(observer);
                    }
                    let t = &calls[i];
                    observer.on_tool_result_id(t["id"].as_str().unwrap_or(""), t["name"].as_str().unwrap_or(""), &done.output);
                    if let Some(post) = &done.post { show_notices(post, observer); }
                    // Kept for an interrupt before the round ends.
                    let id = t["id"].as_str().unwrap_or("").to_string();
                    self.finished.lock().unwrap().insert(id, tool_result(t, &done.output));
                    ran[i] = Some(done);
                }
            }
        }
        while let Ok(nested) = shown_rx.try_recv() {
            nested.show(observer);
        }
        observer.on_waiting(&[]);
        if forks {
            self.subagents.set_fork_base(None);
        }

        let mut results = Vec::with_capacity(ran.len());
        let mut halt = None;
        let mut batch = self.hooks.has(Event::PostToolBatch).then(Vec::new);
        for (t, done) in calls.iter().zip(ran) {
            let Ran { output, check, post } = done.unwrap();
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
            let outcome = self.hooks.run(Event::PostToolBatch, &[], json!({"tool_calls": batch}), model).await;
            show_notices(&outcome, observer);
            halt = halt.or(outcome.halt);
            for text in outcome.context {
                results.push(json!({"type": "text", "text": hooks::feedback(Event::PostToolBatch, &text)}));
            }
        }
        // A hook said to stop (`continue: false`): the turn ends here.
        let Some(reason) = halt else { return (results, false) };
        let reason = if reason.is_empty() { String::new() } else { format!(": {reason}") };
        observer.on_hook(&format!("A hook stopped the turn{reason}"));
        results.push(json!({"type": "text", "text": format!("[Stopped by a hook{reason}]")}));
        (results, true)
    }

    /// What `fork_session` forks for this conversation: its saved session
    /// and completed history (not the turn being answered).
    fn fork_source(&self) -> Option<crate::tools::fork::Source> {
        let autosave = self.autosave.as_ref()?;
        let mut meta = autosave.meta();
        meta.model = self.client.spec().to_string();
        let end = self.turn_start.unwrap_or(self.messages.len()).min(self.messages.len());
        Some(crate::tools::fork::Source {
            store: autosave.store(),
            meta,
            messages: self.messages[..end].to_vec(),
        })
    }

    /// Runs `call` unless its streamed input was not valid JSON, its
    /// PreToolUse hooks (`check`) or the permissions refuse it.
    /// The calls a `code` script makes go to `shown`.
    async fn run_call(&self, call: &Value, check: Outcome, invalid: &HashMap<String, String>, shown: Shown) -> Ran {
        let (id, name) = (call["id"].as_str().unwrap_or(""), call["name"].as_str().unwrap_or(""));
        if let Some(raw) = invalid.get(id) {
            return Ran::refused(ToolOutput::error(json!({"INVALID_JSON": raw}).to_string()), check);
        }
        let (tools, hooks, permissions, model) = (&self.tools, &self.hooks, &self.permissions, self.client.spec());
        let caller = Caller { tools, hooks, permissions, model, shown };
        caller.run(id, name, &call["input"], check).await
    }
}

/// Where the calls a `code` script makes are sent to be shown.
type Shown = tokio::sync::mpsc::UnboundedSender<NestedEvent>;

/// A call a `code` script made, for the frontend: it started, a hook has a
/// notice about it, or it ended.
enum NestedEvent {
    Call { id: String, name: String, input: Value },
    Notices(Vec<String>),
    Result { id: String, name: String, output: ToolOutput },
}

impl NestedEvent {
    fn show(self, observer: &mut dyn Observer) {
        match self {
            Self::Call { id, name, input } => observer.on_tool_call_id(&id, &name, &input),
            Self::Notices(notices) => notices.iter().for_each(|n| observer.on_hook(n)),
            Self::Result { id, name, output } => observer.on_tool_result_id(&id, &name, &output),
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
            let text = hooks::feedback(Event::PreToolUse, &format!("The call was blocked: {reason}"));
            return Ran::refused(ToolOutput::error(text), check);
        }
        if check.halt.is_some() {
            return Ran::refused(ToolOutput::error("The call was not run: a hook stopped the turn"), check);
        }
        let input = check.updated_input.clone().unwrap_or_else(|| input.clone());
        if let Err(reason) = self.permitted(name, &input, &check).await {
            if self.hooks.has(Event::PermissionDenied) {
                let fields = json!({"tool_name": hooks::hook_tool_name(name), "tool_use_id": id,
                    "tool_input": hooks::input_for_hook(name, &input), "reason": reason});
                self.hooks.run(Event::PermissionDenied, &self.hooks.names(name), fields, self.model).await;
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
        };
        let label = self.hooks.subagent_label();
        let session = self.hooks.session_id();
        let run = crate::chrome::scope(&session, self.tools.run(name, input.clone()));
        let run = permissions::scope(self.permissions.clone(), label.clone(), run);
        let mut output = crate::tools::question::scope(self.permissions.asker(), label, NESTED.scope(nested, run)).await;
        let mut post = self.hooks.post_tool_use(name, id, &input, &output, self.model).await;
        if let Some(reason) = halted.lock().unwrap().take() {
            post.halt = post.halt.or(Some(reason));
        }
        let event = if output.is_error { Event::PostToolUseFailure } else { Event::PostToolUse };
        if let Some(text) = &post.updated_output {
            output.content = text.clone();
            output.value = None;
            output.notes = None;
        }
        let added = check.context.iter().map(|c| hooks::feedback(Event::PreToolUse, c));
        let added = added.chain(post.block.iter().chain(&post.context).map(|c| hooks::feedback(event, c)));
        for text in added {
            // A script gets the text, with what the hooks added to it.
            output.value = None;
            output.content.truncate(output.content.trim_end().len());
            output.content.push_str(&format!("\n\n{text}"));
        }
        Ran { output, check, post: Some(post) }
    }

    /// Whether the call of `name` with `input` may run: what the permission
    /// rules and mode say, after PreToolUse hooks (`check`), and if they say
    /// to ask, PermissionRequest hooks or the user. `Err` is what the model
    /// is told when it does not run.
    async fn permitted(&self, name: &str, input: &Value, check: &Outcome) -> Result<(), String> {
        let tool = self.tools.get(name).map(|t| t.as_ref());
        let reason = match self.permissions.decide(name, tool, input, check.permission.as_ref()) {
            Decision::Allow => return Ok(()),
            Decision::Deny(reason) => return Err(reason),
            Decision::Ask(reason) => reason,
        };
        let suggestions = self.permissions.suggestions(name, input);
        let hooked = self.hooks.permission_request(name, input, &suggestions, self.model).await;
        if let Some(reason) = hooked.block {
            return Err(format!("A PermissionRequest hook denied this call: {reason}"));
        }
        if hooked.permission == Some(permissions::HookDecision::Allow) {
            return Ok(());
        }
        let agent = self.hooks.subagent_label();
        let request = Request { tool: name.to_string(), input: input.clone(), reason, suggestions, agent };
        self.permissions.ask(request).await
    }
}

/// The result block for `call`, the model's, with `output`.
fn tool_result(call: &Value, output: &ToolOutput) -> Value {
    json!({"type": "tool_result", "tool_use_id": call["id"], "content": output.to_result_content(), "is_error": output.is_error})
}

/// The conversation a tool's call runs for, for the calls a `code` script
/// makes, where one of their hooks says to stop the turn, and where they
/// are shown.
#[derive(Clone)]
struct Nested {
    can_read: bool,
    hooks: Hooks,
    permissions: Arc<Permissions>,
    model: String,
    halted: Arc<Mutex<Option<String>>>,
    shown: Shown,
}

tokio::task_local! {
    static NESTED: Nested;
}

/// An exact edit can check a snippet against the file itself only when
/// the equivalent Read needs no permission or hook handling. Outside the
/// agent, subagents without Read, and when in doubt, require a normal Read.
pub(crate) fn may_read_for_edit(path: &std::path::Path) -> bool {
    NESTED.try_with(|n| {
        if !n.can_read || n.hooks.has(Event::PreToolUse) || n.hooks.has(Event::PostToolUse) {
            return false;
        }
        let Ok(real) = path.canonicalize() else { return false };
        let read = crate::tools::ReadTool::new(Default::default());
        [path, real.as_path()].into_iter().all(|p| {
            n.permissions.decide("read", Some(&read), &json!({"path": p}), None) == Decision::Allow
        })
    }).unwrap_or(false)
}

/// Runs a call of `name` with `input` that a `code` script made, from
/// `tools` (what the script may call), as a call the model made directly
/// would run: input normalized, PreToolUse hooks, permissions (asking if
/// they say to), PostToolUse hooks. The frontend shows it as it would that
/// call, under an id of its own. Returns its output, and whether a hook
/// stopped the turn, which then stops once the `code` call returns.
/// Outside a conversation's call it refuses, except in tests, where it
/// only runs the tool.
pub(crate) async fn run_nested(tools: &ToolRegistry, name: &str, mut input: Value) -> (ToolOutput, bool) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    tools.normalize_input(name, &mut input);
    if tools.get(name).is_none() {
        return (ToolOutput::error(format!("Unknown tool: {name}")), false);
    }
    let Ok(nested) = NESTED.try_with(Clone::clone) else {
        // Never skip the hooks and permissions outside tests.
        #[cfg(test)]
        return (tools.run(name, input).await, false);
        #[cfg(not(test))]
        return (ToolOutput::error("This call has no conversation to run in (internal error)"), false);
    };
    let id = format!("code_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let mut check = nested.hooks.pre_tool_use(name, &id, &input, &nested.model).await;
    if let Some(updated) = &mut check.updated_input {
        tools.normalize_input(name, updated);
    }
    let shown = check.updated_input.clone().unwrap_or_else(|| input.clone());
    let _ = nested.shown.send(NestedEvent::Call { id: id.clone(), name: name.to_string(), input: shown });
    let _ = nested.shown.send(NestedEvent::Notices(check.notices.clone()));
    let mut unfinished = Unfinished(Some((nested.shown.clone(), id.clone(), name.to_string())));
    let (hooks, permissions, model) = (&nested.hooks, &nested.permissions, nested.model.as_str());
    let caller = Caller { tools, hooks, permissions, model, shown: nested.shown.clone() };
    let Ran { output, check, post } = caller.run(&id, name, &input, check).await;
    unfinished.0 = None;
    let result = NestedEvent::Result { id, name: name.to_string(), output: output.clone() };
    let _ = nested.shown.send(result);
    if let Some(post) = &post {
        let _ = nested.shown.send(NestedEvent::Notices(post.notices.clone()));
    }
    let Some(reason) = check.halt.or(post.and_then(|p| p.halt)) else { return (output, false) };
    *nested.halted.lock().unwrap() = Some(reason);
    (output, true)
}

/// A script's call under way: dropped before it ends (the script ended
/// without awaiting it, timed out or was interrupted), it is shown as
/// cancelled.
struct Unfinished(Option<(Shown, String, String)>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some((shown, id, name)) = self.0.take() {
            let output = ToolOutput::error("Cancelled: the script ended before this call did.");
            let _ = shown.send(NestedEvent::Result { id, name, output });
        }
    }
}
