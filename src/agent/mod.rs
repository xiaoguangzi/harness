//! The agent loop: send the conversation, run any requested tools, send the
//! results back, and repeat until the model ends its turn.

mod calls;
mod compact;
mod deferred;
mod inbox;
mod usage;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::extensions::hooks::{self, Event, Hooks, Outcome};
use crate::llm::{Client, Message, Response, StreamEvent, ToolDef, Usage, advisor};
use crate::security::permissions::{Mode, Permissions};
use crate::session::checkpoint::FileHistory;
use crate::subagent::Subagents;
use crate::tools::shells::Shells;
use crate::tools::{ToolOutput, ToolRegistry};

pub use compact::is_compacted;
pub(crate) use calls::{may_read_for_edit, run_nested};
pub use inbox::Inbox;
#[cfg(test)]
pub(crate) use compact::tests as mock;
pub use usage::UsageLog;

/// Told to the model about a turn the user cancelled.
pub const INTERRUPTED: &str = "[Interrupted by the user]";
/// Tells the model plan mode went on or off.
const PLAN_ON: &str = "<permission-mode>Plan mode is on: research with the tools that only read, then present a plan for \
the user to approve. Don't change files or run commands that change things; such calls are refused until the user \
turns plan mode off.</permission-mode>";
const PLAN_OFF: &str = "<permission-mode>Plan mode is off: you may change things now, such as carrying out the plan \
the user approved.</permission-mode>";
/// Tells the model it can consult the advisor, and when: the guidance
/// Anthropic's advisor tool docs give for coding work, where models left to
/// the tool's own description call it too seldom (see [`advisor_guidance`]).
pub const ADVISOR_START: &str = "<advisor>";
const ADVISOR_ON: &str = "<advisor>You have access to an `advisor` tool backed by a stronger reviewer model. It takes \
no parameters: when you call it, your entire conversation history is forwarded, so it sees the task, every tool call \
you've made and every result you've seen.

Call the advisor before substantive work: before writing, before committing to an interpretation, before building on \
an assumption. If the task needs orientation first (finding files, seeing what's there), do that, then call it. \
Orientation is not substantive work; writing, editing and declaring an answer are. Also call it when you believe the \
task is complete (make your deliverable durable first: write the file, commit the change), when stuck (errors \
recurring, an approach not converging, results that don't fit), and when considering a change of approach. On tasks \
longer than a few steps, call it at least once before committing to an approach and once before declaring done; on \
short reactive tasks where the next action follows from the output you just read, you don't need to.

Give the advice serious weight. If you follow a step and it fails empirically, or you have primary-source evidence \
that contradicts a specific claim, adapt. If what you found points one way and the advisor another, don't silently \
switch: surface the conflict in one more advisor call.</advisor>";
/// The docs' block for Haiku on coding work, in place of [`ADVISOR_ON`]:
/// it applies the default guidance too conservatively there.
const ADVISOR_HAIKU: &str = "<advisor>You have access to an `advisor` tool backed by a stronger reviewer model. It takes \
no parameters: when you call it, your entire conversation history is forwarded, so it sees the task, every tool call \
you've made and every result you've seen.

Call the advisor before substantive work: before writing, before committing to an interpretation, before building on \
an assumption. If the task needs orientation first (finding files, seeing what's there), do that, then call it. \
Orientation is not substantive work; writing, editing and declaring an answer are. Also call it when you believe the \
task is complete (make your deliverable durable first), when stuck, and when considering a change of approach.

Give the advice serious weight. If you follow a step and it fails empirically, or you have primary-source evidence \
that contradicts a specific claim, adapt. If what you found points one way and the advisor another, don't silently \
switch: surface the conflict in one more advisor call.

Call the advisor for design, architecture and risk questions where you won't touch a file. If your response would be \
analysis or a recommendation with no other tool calls, call it first.

Hard rule: your first edit, write or state-changing bash call on a task must be preceded by an advisor call in the \
same or an earlier turn. Read-only orientation commands (ls, cat, grep, find) are not state-changing. This is a \
checkpoint, not a difficulty judgment. It applies to one-line edits too.</advisor>";
const ADVISOR_OFF: &str = "<advisor>The advisor is off now: the `advisor` tool is no longer available.</advisor>";

/// What the model `spec` is told when it has the advisor, as Anthropic's
/// advisor docs suggest for coding work: Sonnet the suggested blocks, Haiku
/// its own; Opus calls it at a fitting rate without them (the docs advise
/// against adding any by default), and Fable, which only Fable advises,
/// is taken to as well.
fn advisor_guidance(spec: &str) -> Option<&'static str> {
    let model = spec.rsplit('/').next().unwrap_or(spec).to_ascii_lowercase();
    if model.contains("haiku") {
        Some(ADVISOR_HAIKU)
    } else if ["opus", "fable", "mythos"].iter().any(|m| model.contains(m)) {
        None
    } else {
        Some(ADVISOR_ON)
    }
}
/// Starts the block that tells the model when the user sent a message.
pub const TIMESTAMP_START: &str = "<timestamp>";
/// How the snapshot of the git repository a session starts with begins.
pub const GIT_STATUS_START: &str = "<git-status>";
/// Comes before a `/btw` question.
const SIDE_QUESTION: &str = "A side question from the user, about the conversation so far. Answer it briefly from what \
you already know, without calling any tools; neither the question nor your answer is kept in the conversation, so \
don't start or plan any work.";

/// Receives progress events so the frontend decides how to display them.
pub trait Observer: Send {
    /// A fragment of assistant text, as it streams in.
    fn on_text_delta(&mut self, text: &str);
    /// The current text block is complete.
    fn on_text_end(&mut self);
    /// A request to the model is about to be sent.
    fn on_request_start(&mut self) {}
    fn on_response_bytes(&mut self, _bytes: usize) {}
    /// A fragment of the model's reasoning; empty when reasoning starts
    /// without visible text.
    fn on_thinking_delta(&mut self, _text: &str) {}
    /// The model started writing a call to `name`; its JSON input follows
    /// in fragments.
    fn on_tool_input_start(&mut self, _name: &str) {}
    fn on_tool_input_delta(&mut self, _json: &str) {}
    fn on_tool_call(&mut self, name: &str, input: &Value);
    fn on_tool_result(&mut self, name: &str, output: &ToolOutput);
    /// Identifies calls independently of their tool name, including repeated
    /// calls to the same tool in one batch. Existing observers keep working.
    fn on_tool_call_id(&mut self, _id: &str, name: &str, input: &Value) {
        self.on_tool_call(name, input);
    }
    fn on_tool_result_id(&mut self, _id: &str, name: &str, output: &ToolOutput) {
        self.on_tool_result(name, output);
    }
    /// Token counts of a request: a finished one, or one that failed
    /// partway (counted as far as its stream got).
    fn on_usage(&mut self, _usage: &Usage) {}
    /// How full the context window is now: tokens the next request would
    /// carry (counted by the last response, plus what came since), and the
    /// window's size.
    fn on_context(&mut self, _used: u64, _window: u64) {}
    /// The response broke off and is requested again after `wait`: what
    /// streamed since the last `on_request_start` is void, and output
    /// starts over. `attempt` counts from 1 to `max`.
    fn on_retry(&mut self, _error: &anyhow::Error, _attempt: u32, _max: u32, _wait: Duration) {}
    /// The conversation is being summarized to make room in the context.
    fn on_compact_start(&mut self) {}
    /// The summary replaced the history: the context went from `before` to
    /// about `after` tokens.
    fn on_compact_end(&mut self, _before: u64, _after: u64) {}
    /// A hook has something for the user: its `systemMessage`, what it
    /// blocked, or how it failed.
    fn on_hook(&mut self, _message: &str) {}
    /// Empty when no tool is waiting; otherwise the task IDs being awaited.
    fn on_waiting(&mut self, _tasks: &[String]) {}
    /// The model consults the advisor, `model`: the response pauses while
    /// it reads the conversation.
    fn on_advisor_start(&mut self, _model: &str) {}
    /// The advisor answered.
    fn on_advisor_result(&mut self, _outcome: &advisor::Outcome) {}
    /// The API refused the advisor for this model, as `reason` says; the
    /// conversation goes on without it.
    fn on_advisor_refused(&mut self, _reason: &str) {}
}

pub struct Agent {
    client: Client,
    tools: ToolRegistry,
    system: String,
    messages: Vec<Message>,
    /// Messages removed from the model context by compaction, retained for CLI viewing.
    archived_messages: Vec<Message>,
    /// Original tool bodies for replay, keyed by active message and block.
    full_results: HashMap<(usize, usize), Value>,
    /// History length when the running turn started; still set on the next
    /// turn only if the previous one was cancelled (its future dropped).
    turn_start: Option<usize>,
    inbox: Arc<Inbox>,
    /// Subagents this conversation started, kept for follow-ups. Their
    /// background reports arrive in `inbox`.
    subagents: Arc<Subagents>,
    /// Commands `bash` runs in the background for this conversation.
    shells: Arc<Shells>,
    /// Tokens used so far, shared with the subagents.
    usage: Arc<UsageLog>,
    /// The files changed since each prompt, as they were before, shared
    /// with the subagents.
    history: Arc<FileHistory>,
    /// Whether `history` is this conversation's, so its prompts start
    /// checkpoints; a subagent's changes go to its parent's.
    checkpoints: bool,
    /// How the next prompt is listed among the checkpoints, if not as its
    /// text.
    next_prompt: Option<String>,
    next_skill: Option<(Box<crate::extensions::skills::Skill>, String, crate::subagent::Forks)>,
    original_client: Option<Client>,
    started: Option<Outcome>,
    /// The history length after the last response, and the tokens that
    /// response reported for everything up to it; `None` once the history
    /// changed otherwise.
    context: Option<(usize, u64)>,
    /// Compactions in the running turn.
    compactions: u32,
    /// Whether a compaction in the running turn took in its prompt.
    turn_compacted: bool,
    hooks: Hooks,
    /// Why the next request starts a session for the SessionStart hooks
    /// (`startup`, `clear`, `resume`, `compact`), if it does; for a
    /// subagent, `startup` runs the SubagentStart hooks.
    session_start: Option<&'static str>,
    /// Whether SessionStart hooks ran for this conversation, so SessionEnd
    /// hooks run when it ends.
    in_session: bool,
    /// Whether a session's first request carries a snapshot of the git
    /// repository (`prompt::git_status`): the frontends' conversations, not
    /// subagents.
    git_status: bool,
    /// Compacts as if the context window were at most this big.
    compact_window: Option<u64>,
    max_turns: Option<u32>,
    pub(crate) color: Option<String>,
    /// Which tool calls run, ask or are refused; shared with the subagents.
    permissions: Arc<Permissions>,
    /// The permission mode the model was last told about, if any.
    told_mode: Option<Mode>,
    /// What the model was last told about the advisor: the guidance for
    /// it, or nothing (or that it is off); `None` before it was told.
    told_advisor: Option<Option<&'static str>>,
    /// Whether this conversation defers tools behind `tool_search`, once
    /// decided (see `deferred`).
    tool_search: Option<bool>,
    /// A model chosen while a turn ran, switched to when the next one
    /// starts: a turn's requests stay on one model.
    switch_to: Arc<Mutex<Option<Client>>>,
    /// Where the conversation is saved after each round of tool calls, if
    /// it is: a crash then loses at most the round under way.
    autosave: Option<crate::session::Autosave>,
    /// The results of the running round's calls that have finished, by
    /// call id: if the turn is interrupted, the model gets these rather
    /// than hear that calls whose effects are done never ran.
    finished: Mutex<HashMap<String, Value>>,
    /// Only text the user actually saw, never incomplete tool JSON or thinking.
    streaming: Mutex<Option<String>>,
}

struct Attempt<'a> {
    hooks: &'a Hooks,
    model: &'a str,
    streaming: &'a Mutex<Option<String>>,
    notices: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl crate::llm::Attempts for Attempt<'_> {
    async fn before(&self) {
        *self.streaming.lock().unwrap() = Some(String::new());
        let outcome = self.hooks.run(Event::PreModelRequest, &[], json!({}), self.model).await;
        self.notices.lock().unwrap().extend(outcome.notices);
    }

    async fn after(&self, result: &Result<Response>) {
        if result.is_err() { self.streaming.lock().unwrap().take(); }
        let fields = json!({
            "status": if result.is_ok() { "completed" } else { "failed" },
            "error": result.as_ref().err().map(crate::llm::retry_reason),
            "token_usage": result.as_ref().ok().and_then(|r| r.usage),
        });
        let outcome = self.hooks.run(Event::PostModelRequest, &[], fields, self.model).await;
        self.notices.lock().unwrap().extend(outcome.notices);
        self.streaming.lock().unwrap().take();
    }
}

impl Agent {
    pub fn new(client: Client, mut tools: ToolRegistry, system: impl Into<String>) -> Self {
        tools.set_multimodal(client.multimodal());
        let inbox = Arc::new(Inbox::default());
        let usage = Arc::new(UsageLog::default());
        let history = Arc::new(FileHistory::default());
        let permissions = Arc::new(Permissions::default());
        let mut hooks = Hooks::default();
        hooks.set_tools(&tools);
        hooks.set_client(client.clone());
        hooks.set_inbox(inbox.clone());
        hooks.set_permissions(permissions.clone());
        let subagents = Arc::new(Subagents::new(inbox.clone(), usage.clone(), history.clone(), hooks.clone()));
        let shells = Arc::new(Shells::new(inbox.clone()));
        Self {
            client,
            tools,
            system: system.into(),
            messages: Vec::new(),
            archived_messages: Vec::new(),
            full_results: HashMap::new(),
            turn_start: None,
            inbox,
            subagents,
            shells,
            usage,
            history,
            checkpoints: true,
            next_prompt: None,
            next_skill: None,
            original_client: None,
            started: None,
            context: None,
            compactions: 0,
            turn_compacted: false,
            hooks,
            session_start: Some("startup"),
            in_session: false,
            git_status: false,
            compact_window: None,
            max_turns: None,
            color: None,
            permissions,
            told_mode: None,
            told_advisor: None,
            tool_search: None,
            switch_to: Arc::default(),
            autosave: None,
            finished: Mutex::default(),
            streaming: Mutex::default(),
        }
    }

    /// Which tool calls run, ask the user or are refused.
    pub fn permissions(&self) -> &Arc<Permissions> {
        &self.permissions
    }

    /// Uses `permissions` from now on, as do the subagents started after.
    #[cfg(test)]
    pub fn set_permissions(&mut self, permissions: Arc<Permissions>) {
        self.hooks.set_permissions(permissions.clone());
        self.subagents.set_hooks(self.hooks.clone());
        self.permissions = permissions;
    }

    /// Tells the model about a change to or from plan mode with the next
    /// request, once per change.
    fn tell_mode(&mut self) {
        let mode = self.permissions.mode();
        let was = self.told_mode.replace(mode);
        if was == Some(mode) || self.hooks.is_subagent() {
            return;
        }
        if mode == Mode::Plan {
            self.inbox.push(PLAN_ON.to_string(), false);
        } else if was == Some(Mode::Plan) {
            self.inbox.push(PLAN_OFF.to_string(), false);
        }
    }

    /// Tells the model, in the next user message, that it has the advisor
    /// and when to consult it, or that it no longer has it: `/advisor`
    /// changes it during a conversation, whose system prompt stays as it
    /// was for the prompt cache. Subagents go by the tool's description.
    fn tell_advisor(&mut self) {
        let on = matches!(self.client.advisor_state(), crate::llm::AdvisorState::On(_));
        let guidance = on.then(|| advisor_guidance(self.client.spec())).flatten();
        let was = self.told_advisor.replace(guidance);
        if was == Some(guidance) || self.hooks.is_subagent() {
            return;
        }
        match guidance {
            Some(text) => self.inbox.push(text.to_string(), false),
            // Told how to use it, and it is gone.
            None if !on && matches!(was, Some(Some(_))) => self.inbox.push(ADVISOR_OFF.to_string(), false),
            None => {}
        }
    }

    /// Has the model told again what it was told about the permission mode
    /// and the advisor, which went with the history.
    pub(super) fn forget_told(&mut self) {
        self.told_mode = None;
        self.told_advisor = None;
    }

    /// The context window the conversation is compacted to fit: the
    /// model's, or a smaller one set with [`Agent::set_compact_window`].
    pub fn context_window(&self) -> u64 {
        self.client.context_window().min(self.compact_window.unwrap_or(u64::MAX))
    }

    /// Only named agents can opt into a lower request budget.
    pub fn set_profile(&mut self, def: &crate::subagent::AgentDef) {
        self.set_compact_window(def.compact_window);
        self.max_turns = def.profile.max_turns;
        self.color.clone_from(&def.profile.color);
    }

    pub fn set_compact_window(&mut self, window: Option<u64>) {
        self.compact_window = window;
    }

    /// Answers `question` from the conversation so far without adding
    /// either to it (`/btw`): one request with the same system prompt and
    /// tools, so it reads the prompt cache, its text streamed to `on_text`.
    pub async fn side_question(&mut self, question: &str, on_text: &mut (dyn FnMut(&str) + Send)) -> Result<String> {
        self.settle();
        let definitions = self.tools.definitions();
        let mut request = self.messages.clone();
        let asked = json!({"type": "text", "text": format!("{SIDE_QUESTION}\n\n{question}")});
        match request.last_mut() {
            Some(last) if last.role == "user" => last.content.push(asked),
            _ => request.push(Message::user(vec![asked])),
        }
        let (log, model) = (&self.usage, self.client.spec());
        let mut on_event = |event: StreamEvent| match event {
            StreamEvent::TextDelta(text) => on_text(text),
            StreamEvent::PartialUsage(usage) => log.record(model, &usage),
            _ => {}
        };
        let client = self.client.for_conversation(&self.hooks.session_id());
        let response = client.create(&self.system, &definitions, &request, &mut on_event).await?;
        if let Some(usage) = &response.usage {
            self.usage.record(self.client.spec(), usage);
        }
        self.usage.record_advisor(&response);
        let answer: String = response.content.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
        if answer.trim().is_empty() {
            bail!("the model gave no answer{}", if response.stop_reason.as_deref() == Some("tool_use") { " (it tried to use a tool)" } else { "" });
        }
        Ok(answer)
    }

    /// Starts a fork's conversation with `messages`, its parent's, whose
    /// last message has calls without results: `results` answer them in
    /// the fork's first message, ahead of its prompt.
    pub fn fork_from(&mut self, messages: Vec<Message>, results: Vec<Value>) {
        self.full_results.clear();
        self.messages = messages;
        self.inbox.push_content(results, false);
    }

    /// The `provider/model` in use.
    pub fn model(&self) -> &str {
        self.client.spec()
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Switches models; the conversation continues on the new one.
    pub fn set_client(&mut self, client: Client) {
        let multimodal = client.multimodal();
        self.hooks.set_client(client.clone());
        self.client = client;
        self.tools.set_multimodal(multimodal);
    }

    /// Where a model chosen while a turn runs waits for the next turn.
    pub fn switch_to(&self) -> &Arc<Mutex<Option<Client>>> {
        &self.switch_to
    }

    /// Switches to the model waiting in [`Agent::switch_to`], if any.
    pub fn switch_now(&mut self) {
        let next = self.switch_to.lock().unwrap().take();
        if let Some(client) = next {
            self.set_client(client);
        }
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// Replaces the tool set, e.g. after the providers were reloaded.
    pub fn set_tools(&mut self, tools: ToolRegistry) {
        self.hooks.set_tools(&tools);
        self.subagents.set_hooks(self.hooks.clone());
        self.tools = tools;
        // The model hears of any change to the deferred tools with the next prompt.
        if self.tool_search.is_some() {
            self.sync_tool_search(&[]);
        }
    }

    /// Replaces the system prompt, for a new conversation.
    pub fn set_system(&mut self, system: String) {
        self.system = system;
    }

    pub fn inbox(&self) -> &Arc<Inbox> {
        &self.inbox
    }

    pub fn subagents(&self) -> &Arc<Subagents> {
        &self.subagents
    }

    pub fn shells(&self) -> &Arc<Shells> {
        &self.shells
    }

    /// The hooks this conversation runs.
    pub fn hooks(&self) -> &Hooks {
        &self.hooks
    }

    /// Runs `hooks` instead, e.g. a subagent's; its subagents get them too.
    /// A subagent's hooks bring its parent's permissions.
    pub fn set_hooks(&mut self, mut hooks: Hooks) {
        match hooks.permissions() {
            Some(permissions) => self.permissions = permissions.clone(),
            None => hooks.set_permissions(self.permissions.clone()),
        }
        hooks.set_tools(&self.tools);
        hooks.set_client(self.client.clone());
        hooks.set_inbox(self.inbox.clone());
        self.subagents.set_hooks(hooks.clone());
        self.hooks = hooks;
    }

    /// The tokens this conversation and its subagents used so far.
    pub fn usage(&self) -> &Arc<UsageLog> {
        &self.usage
    }

    /// Counts this agent's requests in `log` too, as a subagent's are in
    /// its parent's.
    pub fn set_usage(&mut self, log: Arc<UsageLog>) {
        self.usage = log;
    }

    /// Saves the conversation through `autosave` after each round of tool
    /// calls in a turn; the frontend still saves it when the turn ends.
    pub fn set_autosave(&mut self, autosave: Option<crate::session::Autosave>) {
        self.autosave = autosave;
    }

    /// Saves the conversation, valid as it is between rounds, and its
    /// checkpoints. A failure is not reported here: the save at the turn's
    /// end reports it.
    fn save_round(&self) {
        if let Some(autosave) = &self.autosave
            && autosave.save(&self.conversation(), self.client.spec()).is_ok()
            && self.checkpoints
        {
            let _ = self.history.save();
        }
    }

    /// The checkpoints of this conversation's prompts.
    pub fn file_history(&self) -> &Arc<FileHistory> {
        &self.history
    }

    /// Keeps the files this agent changes in `history`, a parent's; its
    /// own prompts start no checkpoints there.
    pub fn set_file_history(&mut self, history: Arc<FileHistory>) {
        self.history = history;
        self.checkpoints = false;
    }

    /// Lists the next prompt among the checkpoints as `text`, e.g. the
    /// `/command` it was made from, rather than as the prompt itself; the
    /// UserPromptSubmit hooks get it too.
    pub fn set_prompt_label(&mut self, text: &str) {
        self.next_prompt = Some(text.to_string());
    }

    /// About how many tokens the next request would take of the context
    /// window.
    pub fn context_tokens(&self) -> u64 {
        self.context_size(&self.tools.definitions())
    }

    /// Forgets the conversation, stopping its subagents and background
    /// commands.
    pub fn clear(&mut self) {
        self.subagents.reset();
        self.shells.reset();
        self.inbox.clear();
        self.messages.clear();
        self.archived_messages.clear();
        self.full_results.clear();
        if let Some(files) = self.tools.files() {
            files.retain(&[]);
        }
        self.turn_start = None;
        self.context = None;
        self.forget_told();
        self.tool_search = None;
        self.tools.renew_code();
        self.started = None;
        self.session_start = Some("clear");
        if self.checkpoints {
            self.history.clear();
        }
    }

    /// The conversation so far.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The full conversation for viewing, including turns removed from model context by compaction.
    pub fn conversation(&self) -> Vec<Message> {
        let mut all: Vec<_> = self.archived_messages.iter().chain(&self.messages).cloned().collect();
        for (&(m, b), body) in &self.full_results {
            all[self.archived_messages.len() + m].content[b]["content"] = body.clone();
        }
        all
    }

    /// Replaces the conversation with a saved one. Subagents it mentions
    /// are gone; the current ones are stopped.
    pub fn restore(&mut self, messages: Vec<Message>) {
        self.clear();
        // A saved viewing history can include turns from before compaction.
        // Keep them visible, but only send the most recent compacted context
        // (and its subsequent turns) to the model after resume.
        let active = messages.iter().rposition(crate::agent::is_compacted);
        if let Some(start) = active {
            self.archived_messages = messages[..start].to_vec();
            self.messages = messages[start..].to_vec();
        } else {
            self.messages = messages;
        }
        self.started = None;
        self.session_start = Some("resume");
    }

    /// Takes the conversation back to just before the prompt whose
    /// checkpoint is at `message`, and returns that prompt. The code stays
    /// as it is (see [`FileHistory::changes`]); the model must read files
    /// again before changing them.
    pub fn rewind(&mut self, message: usize) -> Option<String> {
        self.settle();
        let checkpoint = self.history.checkpoints().into_iter().find(|c| c.message == message)?;
        self.messages.truncate(message);
        self.full_results.retain(|&(m, _), _| m < message);
        self.archived_messages.clear();
        self.history.truncate(message);
        self.context = None;
        if let Some(files) = self.tools.files() {
            files.retain(&[]);
        }
        Some(checkpoint.prompt)
    }

    /// Repairs the history after a cancelled turn now, rather than when the
    /// next turn starts, e.g. before saving it.
    pub fn settle(&mut self) {
        if self.turn_start.take().is_some() {
            self.repair_after_interrupt();
        }
        if let Some(original) = self.original_client.take() { self.set_client(original); }
    }

    /// Frontends call this after dropping a cancelled future. Report it
    /// before a new turn can reuse this conversation and its hook state.
    pub async fn finish_cancelled(&mut self) {
        if self.turn_start.is_some() {
            let hooks = self.hooks.clone();
            let model = self.client.spec().to_string();
            let active = self.streaming.lock().unwrap().is_some();
            self.settle();
            if active {
                let fields = json!({"status": "cancelled", "error": null, "token_usage": null});
                hooks.run(Event::PostModelRequest, &[], fields, &model).await;
            }
            if !hooks.is_subagent() {
                hooks.run(Event::Interrupt, &[], json!({"reason": "interrupted"}), &model).await;
            }
        } else {
            self.settle();
        }
    }

    /// Delay expansion until the frontend can answer approval requests,
    /// after SessionStart and UserPromptSubmit, in the current worktree.
    pub fn queue_skill(&mut self, skill: Box<crate::extensions::skills::Skill>, args: String, forks: crate::subagent::Forks) {
        self.next_skill = Some((skill, args, forks));
    }

    /// Text of the last assistant message from index `since` on: a
    /// subagent's answer. Its text blocks are one run of text, possibly
    /// split mid-sentence.
    pub fn last_text(&self, since: usize) -> String {
        let written = self.messages.get(since..).unwrap_or_default();
        let Some(last) = written.iter().rev().find(|m| m.role == "assistant") else {
            return String::new();
        };
        let texts: Vec<&str> =
            last.content.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
        texts.concat()
    }

    /// Runs one user turn to completion. `content` is the user message's
    /// content blocks (the prompt plus any attachments); what waits in the
    /// inbox goes first. Empty `content` runs a turn for the inbox alone,
    /// and does nothing if that is empty too. The history only ever grows
    /// by appending, so earlier turns (and their thinking blocks) stay
    /// intact, except that a compaction replaces it when the context fills
    /// up (see `compact`).
    pub async fn run_turn(&mut self, content: Vec<Value>, observer: &mut dyn Observer) -> Result<()> {
        self.finish_cancelled().await;
        self.hooks.start_turn();
        self.switch_now();
        let next = self.next_skill.take();
        if let Some((skill, _, _)) = &next && skill.fork.is_none()
            && let Some(model) = &skill.options.model
        {
            let client = self.client.switch(model)?;
            self.original_client = Some(self.client.clone());
            self.set_client(client);
        }
        let client = self.client.clone();
        let files = self.tools.files().cloned().unwrap_or_default();
        let hooks = self.hooks.clone();
        let permissions = self.permissions.clone();
        let label = hooks.subagent_label();
        let turn = Box::pin(self.turn(content, observer, next));
        let result = crate::extensions::skills::scope(hooks, &client, files,
            crate::security::permissions::scope(permissions, label, turn)).await;
        if let Some(original) = self.original_client.take() { self.set_client(original); }
        result
    }

    async fn turn(&mut self, mut content: Vec<Value>, observer: &mut dyn Observer,
        next: Option<(Box<crate::extensions::skills::Skill>, String, crate::subagent::Forks)>) -> Result<()>
    {
        // What the user typed: hooks see a `/command` before it was expanded.
        let typed = self.next_prompt.take().unwrap_or_else(|| prompt_text(&content));
        let prompt = (!content.is_empty()).then(|| typed.clone());
        // What the user sends notes the time; tool results don't. It is kept
        // in the history and the system prompt stays as it was, so the
        // cached prefix of the conversation still applies.
        let stamp = prompt.as_ref().and_then(|_| crate::prompt::timestamp()).map(|now| {
            json!({"type": "text", "text": format!("{TIMESTAMP_START}{now}</timestamp>")})
        });
        if !content.is_empty() && !self.hooks.is_subagent() {
            if let Some(source) = self.session_start && self.started.is_none() {
                self.in_session = true;
                self.started = Some(self.hooks.session_start(source, self.client.spec()).await);
            }
            let prompt_index = content.len() - 1;
            self.prompt_hooks(&typed, &mut content, observer).await?;
            if let Some((skill, args, forks)) = next {
                let fields = json!({
                    "expansion_type": "slash_command", "command_name": skill.name, "command_args": args,
                    "command_source": skill.source(), "prompt": typed,
                });
                let event = Event::UserPromptExpansion;
                let outcome = self.hooks.run(event, &[&skill.name], fields, self.client.spec()).await;
                show_notices(&outcome, observer);
                if let Some(reason) = outcome.block.or(outcome.halt) {
                    bail!("a UserPromptExpansion hook blocked the prompt: {reason}");
                }
                for text in outcome.context {
                    content.push(json!({"type": "text", "text": hooks::feedback(event, &text)}));
                }
                let expanded = if skill.fork.is_some() {
                    forks.run_for_user(&skill, &args, self.subagents.clone(), self.client.clone()).await
                } else {
                    skill.invocation_prompt(&args).await
                }.map_err(anyhow::Error::msg)?;
                content[prompt_index] = json!({"type": "text", "text": expanded});
            }
        }
        let mut arrived = self.inbox.take();
        if content.is_empty() && arrived.is_empty() {
            return Ok(());
        }
        // Only for a turn that runs: what they push would start one.
        self.tell_mode();
        self.tell_advisor();
        arrived.extend(self.inbox.take());
        let session_start = self.session_start;
        if let Some(prompt) = prompt.filter(|_| self.checkpoints) {
            self.history.begin(self.messages.len(), prompt);
        }
        // Tool results that arrived for a fork must come first.
        let notice = self.sync_tool_search(&[]);
        self.turn_start = Some(self.messages.len());
        (self.compactions, self.turn_compacted) = (0, false);
        self.messages.push(Message::user(arrived.iter().cloned().chain(notice).chain(stamp).chain(content).collect()));
        let (subagents, client, shells) = (self.subagents.clone(), self.client.clone(), self.shells.clone());
        let nested = self.hooks.is_subagent();
        let history = self.history.clone();
        let turn = crate::subagent::scope(subagents, client, nested, Box::pin(self.run_loop(observer)));
        let result = crate::session::checkpoint::scope(history, crate::tools::shells::scope(shells, turn)).await;
        if result.is_err() {
            // A compaction moves the turn's start.
            let turn_start = self.turn_start.unwrap_or_default();
            self.repair_after_error(turn_start);
            if self.checkpoints {
                self.history.truncate(self.messages.len());
            }
            // A turn that got nowhere is removed, but what had arrived for
            // the model stays: it can't be sent again.
            if self.messages.len() == turn_start && !arrived.is_empty() && !self.turn_compacted {
                self.messages.push(Message::user(arrived));
            }
            // What SessionStart hooks added went with the turn.
            if self.messages.len() <= turn_start {
                self.session_start = self.session_start.or(session_start);
            }
        }
        self.turn_start = None;
        result
    }

    /// Runs the UserPromptSubmit hooks on `typed`, the prompt as the user
    /// typed it: they may refuse it, or add to `content`.
    async fn prompt_hooks(&mut self, typed: &str, content: &mut Vec<Value>, observer: &mut dyn Observer) -> Result<()> {
        let outcome = self.hooks.user_prompt_submit(typed, self.client.spec()).await;
        show_notices(&outcome, observer);
        if let Some(reason) = outcome.block.or(outcome.halt) {
            let reason = if reason.is_empty() { String::new() } else { format!(": {reason}") };
            bail!("a UserPromptSubmit hook blocked the prompt{reason}");
        }
        let added = outcome.context.iter().map(|c| hooks::feedback(Event::UserPromptSubmit, c));
        content.extend(added.map(|text| json!({"type": "text", "text": text})));
        Ok(())
    }

    /// Runs the SessionStart hooks if a session starts with this request,
    /// or a subagent's SubagentStart hooks before its first one; what they
    /// add goes with it.
    async fn session_hooks(&mut self, observer: &mut dyn Observer) {
        let Some(source) = self.session_start.take() else { return };
        // In the first user message, not the system prompt, whose cached
        // prefix other conversations in the project share.
        if self.git_status
            && matches!(source, "startup" | "clear")
            && let Some(status) = crate::prompt::git_status(&crate::tools::workdir::get()).await
            && let Some(last) = self.messages.last_mut().filter(|m| m.role == "user")
        {
            last.content.insert(0, json!({"type": "text", "text": status}));
        }
        let (event, outcome) = if self.hooks.is_subagent() {
            if source != "startup" {
                return;
            }
            (Event::SubagentStart, self.hooks.subagent_start(self.client.spec()).await)
        } else {
            self.in_session = true;
            let outcome = match self.started.take() {
                Some(outcome) => outcome,
                None => self.hooks.session_start(source, self.client.spec()).await,
            };
            (Event::SessionStart, outcome)
        };
        show_notices(&outcome, observer);
        if let Some(reason) = &outcome.block {
            observer.on_hook(&format!("{} hook: {reason}", event.as_str()));
        }
        let added: Vec<Value> =
            outcome.context.iter().map(|c| json!({"type": "text", "text": hooks::feedback(event, c)})).collect();
        if added.is_empty() {
            return;
        }
        match self.messages.last_mut() {
            Some(last) if last.role == "user" => last.content.extend(added),
            _ => self.messages.push(Message::user(added)),
        }
    }

    /// Has a session's first request carry a snapshot of the git repository.
    pub fn set_git_status(&mut self, on: bool) {
        self.git_status = on;
    }

    /// Runs the SessionEnd hooks for `reason` if this conversation started a
    /// session, before it is cleared, replaced or dropped; returns what
    /// they have for the user.
    pub async fn end_session(&mut self, reason: &str) -> Vec<String> {
        if !std::mem::take(&mut self.in_session) {
            return Vec::new();
        }
        let outcome = self.hooks.session_end(reason, self.client.spec()).await;
        let mut notices = outcome.notices;
        notices.extend(outcome.block.map(|reason| format!("SessionEnd hook: {reason}")));
        notices
    }

    /// Leaves the history valid after a failed turn. Tool calls that never
    /// got results are dropped; tool rounds that did run are kept, so the
    /// model knows about their side effects. A turn that got nowhere is
    /// removed entirely, so the user can simply retry.
    fn repair_after_error(&mut self, turn_start: usize) {
        let unanswered = self
            .messages
            .last()
            .is_some_and(|m| m.role == "assistant" && m.content.iter().any(|b| b["type"] == "tool_use"));
        if unanswered {
            self.messages.pop();
        }
        self.drop_unanswered_server_calls();
        if self.messages.len() == turn_start + 1 {
            self.messages.truncate(turn_start);
        }
        self.context = None;
    }

    /// Leaves the history valid after a cancelled turn, keeping what the
    /// user asked for so the model knows the request was cut short. Tool
    /// calls that finished before it get their results; those that never
    /// did get error results saying so.
    fn repair_after_interrupt(&mut self) {
        let mut finished = std::mem::take(&mut *self.finished.lock().unwrap());
        self.drop_unanswered_server_calls();
        if let Some(partial) = self.streaming.lock().unwrap().take().filter(|s| !s.is_empty()) {
            let text = json!({"type": "text", "text": partial});
            if let Some(last) = self.messages.last_mut().filter(|m| m.role == "assistant") {
                last.content.push(text);
            } else {
                self.messages.push(Message { role: "assistant", content: vec![text], source: Some(self.client.spec().into()) });
            }
            self.messages.push(Message::user(vec![json!({"type": "text", "text": INTERRUPTED})]));
            self.context = None;
            return;
        }
        let Some(last) = self.messages.last_mut() else { return };
        let note = json!({"type": "text", "text": INTERRUPTED});
        if last.role == "user" {
            last.content.push(note);
            return;
        }
        let mut results: Vec<Value> = last
            .content
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|t| {
                let done = t["id"].as_str().and_then(|id| finished.remove(id));
                done.unwrap_or_else(|| json!({"type": "tool_result", "tool_use_id": t["id"], "content": INTERRUPTED, "is_error": true}))
            })
            .collect();
        if !results.is_empty() {
            results.push(note);
            self.messages.push(Message::user(results));
            self.fold_repeated_results();
        }
    }

    /// Takes the server tool calls (`server_tool_use`) that have no result
    /// out of a last assistant message, as a paused response (`pause_turn`)
    /// can leave them: the API runs them when that message is sent last, to
    /// go on with it, and may refuse them before another message. The
    /// message goes if nothing but thinking is left of it.
    fn drop_unanswered_server_calls(&mut self) {
        let Some(last) = self.messages.last_mut().filter(|m| m.role == "assistant") else { return };
        let answered: HashSet<String> =
            last.content.iter().filter_map(|b| b["tool_use_id"].as_str()).map(str::to_string).collect();
        let before = last.content.len();
        last.content.retain(|b| b["type"] != "server_tool_use" || b["id"].as_str().is_some_and(|id| answered.contains(id)));
        if last.content.len() == before {
            return;
        }
        let thinking = |b: &Value| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking" | "openai_reasoning"));
        if last.content.iter().all(thinking) {
            self.messages.pop();
        }
        // The size counted with it no longer holds.
        self.context = None;
    }

    async fn run_loop(&mut self, observer: &mut dyn Observer) -> Result<()> {
        // Advertise one discovery interface. Keep the underlying tools
        // registered for scripts, older histories and restricted agents.
        let mut definitions = self.tools.definitions();
        let mut via_code = self.tools.get("code").is_some_and(|code| {
            self.permissions.decide("code", Some(code.as_ref()), &json!({}), None)
                == crate::security::permissions::Decision::Allow
        });
        if via_code {
            definitions.retain(|d| !matches!(d.name.as_str(), "read" | "glob" | "grep"));
        }
        // Whether a Stop hook already kept this turn going.
        let mut stop_hook_active = false;
        // Whether the last response paused, to be sent back as it is.
        let mut paused = false;
        let mut requests = 0u64;

        loop {
            if self.max_turns.is_some_and(|n| requests >= u64::from(n)) {
                bail!("agent reached its configured maxTurns limit ({requests})");
            }
            requests += 1;
            // What arrived meanwhile goes after the prompt or the tool
            // results; a paused response goes on first.
            let arrived = if std::mem::take(&mut paused) { Vec::new() } else { self.inbox.take() };
            if !arrived.is_empty() {
                match self.messages.last_mut() {
                    Some(last) if last.role == "user" => last.content.extend(arrived),
                    _ => self.messages.push(Message::user(arrived)),
                }
            }
            self.compact_if_full(&definitions, observer).await?;
            self.session_hooks(observer).await;
            let response = self.request(&definitions, observer).await?;
            let stop_reason = response.stop_reason.as_deref().unwrap_or("");

            if stop_reason == "refusal" {
                let detail = response.stop_details.map(|d| d.to_string()).unwrap_or_default();
                bail!("the model declined this request {detail}");
            }

            let context = response.context();
            let content = response.content;
            let tool_uses: Vec<Value> =
                content.iter().filter(|b| b["type"] == "tool_use").cloned().collect();
            self.messages.push(Message { role: "assistant", content, source: Some(self.client.spec().to_string()) });
            if let Some(tokens) = context {
                self.context = Some((self.messages.len(), tokens));
            }
            observer.on_context(self.context_tokens(), self.context_window());

            match stop_reason {
                "tool_use" => {}
                // Some gateways leave the reason out, or say `end_turn`, after
                // tool calls: the calls stand, and must have results.
                "" | "end_turn" if !tool_uses.is_empty() => {}
                // A server tool paused the response: it goes on from here.
                "pause_turn" => {
                    paused = true;
                    continue;
                }
                "max_tokens" if !tool_uses.is_empty() => {
                    // A tool_use block cut off by max_tokens may carry partial
                    // input; don't execute it.
                    bail!("response hit max_tokens while writing a tool call; raise HARNESS_MAX_TOKENS");
                }
                "max_tokens" => {
                    observer.on_text_delta("[stopped: max_tokens reached]");
                    observer.on_text_end();
                    return Ok(());
                }
                // Another reason may have cut a call short, as max_tokens can.
                _ if !tool_uses.is_empty() => bail!("the response stopped ({stop_reason}) while it made tool calls; they were not run"),
                // Something arrived while the model was answering: it
                // carries on with that rather than end the turn.
                _ if self.inbox.wants_turn() => continue,
                // A Stop hook may send the model back to work.
                _ if self.stop_hooks(&mut stop_hook_active, observer).await => continue,
                _ => return Ok(()),
            }

            let (mut results, halted) = self.run_calls(&tool_uses, &response.invalid_tool_inputs, observer).await;
            // A blocked script, syntax error or timeout should never strand
            // a model that needs the simpler interface. Retry nothing here.
            if via_code && tool_uses.iter().zip(&results).any(|(call, result)| {
                call["name"] == "code" && result["is_error"] == true
            }) {
                via_code = false;
                definitions = self.tools.definitions();
                results.push(json!({"type":"text", "text":"Direct lookup tools are available again for this turn. Check for partial changes before retrying."}));
            }
            self.messages.push(Message::user(results));
            self.fold_repeated_results();
            self.finished.lock().unwrap().clear();
            self.save_round();
            if halted {
                return Ok(());
            }
        }
    }

    /// Sends the conversation, streaming what comes back to `observer`, and
    /// counts the tokens it took.
    async fn request(&self, definitions: &[ToolDef], observer: &mut dyn Observer) -> Result<Response> {
        let (log, model) = (&self.usage, self.client.spec());
        let mut on_event = |event: StreamEvent| match event {
            StreamEvent::RequestStart => observer.on_request_start(),
            StreamEvent::ResponseBytes(bytes) => observer.on_response_bytes(bytes),
            StreamEvent::TextDelta(text) => {
                if let Some(partial) = self.streaming.lock().unwrap().as_mut() { partial.push_str(text); }
                observer.on_text_delta(text);
            }
            StreamEvent::TextEnd => observer.on_text_end(),
            StreamEvent::ThinkingDelta(text) => observer.on_thinking_delta(text),
            StreamEvent::ToolInputStart(name) => observer.on_tool_input_start(name),
            StreamEvent::ToolInputDelta(json) => observer.on_tool_input_delta(json),
            StreamEvent::PartialUsage(usage) => {
                log.record(model, &usage);
                observer.on_usage(&usage);
            }
            StreamEvent::Retry { error, attempt, max, wait } => observer.on_retry(error, attempt, max, wait),
            StreamEvent::AdvisorStart(model) => observer.on_advisor_start(model),
            StreamEvent::AdvisorResult(outcome) => observer.on_advisor_result(&outcome),
            StreamEvent::AdvisorRefused(reason) => observer.on_advisor_refused(reason),
        };
        let mut client = self.client.for_conversation(&self.hooks.session_id());
        if let Some(effort) = crate::extensions::skills::effort() { client.set_effort(Some(effort)); }
        let deny = crate::extensions::skills::active_rules(true);
        let available;
        let definitions = if deny.is_empty() { definitions } else {
            available = definitions.iter().filter(|def| !deny.iter().any(|rule| rule.matches(&def.name, &Value::Null)))
                .cloned().collect::<Vec<_>>();
            available.as_slice()
        };
        let attempt = Attempt { hooks: &self.hooks, model, streaming: &self.streaming, notices: Mutex::default() };
        let response = Box::pin(client.create_observed(
            &self.system, definitions, &self.messages, &mut on_event, Some(&attempt),
        )).await;
        for text in attempt.notices.into_inner().unwrap() { observer.on_hook(&text); }
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                let details = crate::llm::retry_reason(&error);
                let kind = match details.to_ascii_lowercase() {
                    s if s.contains("429") || s.contains("rate limit") => "rate_limit",
                    s if s.contains("401") || s.contains("authentication") => "authentication_failed",
                    s if s.contains("403") => "permission_error",
                    s if s.contains("overloaded") || s.contains("529") => "server_overloaded",
                    _ => "unknown",
                };
                let fields = json!({"error":kind, "error_details":details, "last_assistant_message":self.last_text(0)});
                let outcome = self.hooks.run(Event::StopFailure, &[kind], fields, model).await;
                show_notices(&outcome, observer);
                return Err(error);
            }
        };
        if let Some(usage) = &response.usage {
            self.usage.record(self.client.spec(), usage);
            observer.on_usage(usage);
        }
        self.usage.record_advisor(&response);
        Ok(response)
    }

    /// Runs the Stop hooks as the model ends its turn; true if one sends it
    /// back to work, with its reason added to the history. `active` says
    /// whether one did already in this turn.
    async fn stop_hooks(&mut self, active: &mut bool, observer: &mut dyn Observer) -> bool {
        let last = self.last_text(self.messages.len() - 1);
        let outcome = self.hooks.stop(*active, &last, self.client.spec()).await;
        show_notices(&outcome, observer);
        let event = self.hooks.stop_event();
        let (None, Some(reason)) = (outcome.halt, outcome.block) else { return false };
        observer.on_hook(&format!("{} hook: {reason}", event.as_str()));
        let feedback = json!({"type": "text", "text": hooks::feedback(event, &reason)});
        self.messages.push(Message::user(vec![feedback]));
        *active = true;
        true
    }
}

/// Whether `block` is the time [`Agent`] noted for a user's message.
pub fn is_timestamp(block: &Value) -> bool {
    block["type"] == "text" && block["text"].as_str().is_some_and(|t| t.starts_with(TIMESTAMP_START))
}

/// Whether `block` is what [`Agent`] adds to a user's message on its own:
/// the time, or the git snapshot a session starts with.
pub fn is_added(block: &Value) -> bool {
    is_timestamp(block) || (block["type"] == "text" && block["text"].as_str().is_some_and(|t| t.starts_with(GIT_STATUS_START)))
}

/// The prompt in a user message's `content`: its last text block.
fn prompt_text(content: &[Value]) -> String {
    let text = content.iter().rev().find(|b| b["type"] == "text").and_then(|b| b["text"].as_str());
    text.unwrap_or_default().to_string()
}

/// Passes what hooks had for the user on to the frontend.
fn show_notices(outcome: &Outcome, observer: &mut dyn Observer) {
    for notice in &outcome.notices {
        observer.on_hook(notice);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::llm::Providers;
    use crate::llm::config::tests::{file, no_env};

    fn agent(messages: Vec<Message>) -> Agent {
        let file = file(json!({
            "model": "gw/m",
            "providers": {"gw": {"protocol": "anthropic", "base_url": "http://127.0.0.1:9", "api_key": "k"}}
        }));
        let client = Client::new(Providers::from_parts(&file, &no_env).unwrap()).unwrap();
        let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
        agent.messages = messages;
        agent
    }

    fn text(t: &str) -> Value {
        json!({"type": "text", "text": t})
    }

    #[test]
    fn interrupted_partial_response_keeps_visible_text_only() {
        let mut a = agent(vec![Message::user(vec![text("hello")])]);
        a.turn_start = Some(0);
        *a.streaming.lock().unwrap() = Some("first half".to_owned());
        a.settle();
        assert_eq!(a.last_text(0), "first half");
        assert_eq!(a.messages[2].content[0]["text"], INTERRUPTED);
        assert!(a.streaming.lock().unwrap().is_none());
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn hooks_around_a_skill_and_batch_run_in_order() {
        let _guard = crate::util::lock_cwd();
        let (client, mut requests) = mock::gateway(|n| match n {
            0 => (vec![
                json!({"type":"tool_use", "id":"a", "name":"missing", "input":{}}),
                json!({"type":"tool_use", "id":"b", "name":"missing", "input":{}})
            ], "tool_use", 5),
            _ => (vec![text("ok")], "end_turn", 6),
        }).await;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events");
        let mut config = json!({});
        for name in ["SessionStart", "UserPromptSubmit", "UserPromptExpansion", "PostToolBatch", "PreModelRequest", "PostModelRequest"] {
            config[name] = command(&format!("cat >> '{0}'; echo >> '{0}'", log.display()));
        }
        let skill = crate::extensions::skills::Skill::inline("hi".into(), "hello $ARGUMENTS", None, None);
        let mut a = Agent::new(client, ToolRegistry::default(), "test");
        a.set_hooks(crate::extensions::hooks::tests::hooks(config));
        a.queue_skill(Box::new(skill), "world".into(), Default::default());
        a.run_turn(vec![text("/hi world")], &mut Notices::default()).await.unwrap();
        assert!(requests.recv().await.unwrap()["messages"].to_string().contains("hello world"));
        let events: Vec<Value> = std::fs::read_to_string(log).unwrap().lines().map(|s| serde_json::from_str(s).unwrap()).collect();
        let names: Vec<_> = events.iter().map(|e| e["hook_event_name"].as_str().unwrap()).collect();
        assert_eq!(names, ["SessionStart", "UserPromptSubmit", "UserPromptExpansion", "PreModelRequest",
            "PostModelRequest", "PostToolBatch", "PreModelRequest", "PostModelRequest"]);
        assert_eq!(events[2]["command_name"], "hi");
        assert_eq!(events[4]["status"], "completed");
        assert_eq!(events[5]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(events[3]["turn_id"], events[7]["turn_id"]);
    }

    #[test]
    fn an_interrupted_request_is_kept_with_a_note() {
        let mut a = agent(vec![Message::user(vec![text("do it")])]);
        a.repair_after_interrupt();
        assert_eq!(a.messages.len(), 1);
        assert_eq!(a.messages[0].content, vec![text("do it"), text(INTERRUPTED)]);
    }

    #[tokio::test]
    async fn calls_done_before_an_interrupt_keep_their_results() {
        let dir = tempfile::tempdir().unwrap();
        let quick = json!({"type": "tool_use", "id": "q1", "name": "glob", "input": {"pattern": "*.none", "path": dir.path()}});
        let slow = json!({"type": "tool_use", "id": "s1", "name": "bash", "input": {"command": "sleep 30"}});
        let (client, _requests) = compact::tests::gateway(move |_| (vec![quick.clone(), slow.clone()], "tool_use", 100)).await;
        let mut agent = Agent::new(client, ToolRegistry::with_defaults(crate::tools::FileTracker::default()), "sys");
        // Signals the first finished tool call, so the turn is dropped once
        // the quick call's result is in, not after a fixed wait.
        struct FirstResult(tokio::sync::mpsc::UnboundedSender<String>);
        impl Observer for FirstResult {
            fn on_text_delta(&mut self, _: &str) {}
            fn on_text_end(&mut self) {}
            fn on_tool_call(&mut self, _: &str, _: &Value) {}
            fn on_tool_result(&mut self, name: &str, _: &ToolOutput) {
                let _ = self.0.send(name.to_string());
            }
        }
        let (tx, mut results) = tokio::sync::mpsc::unbounded_channel();
        let mut observer = FirstResult(tx);
        {
            let turn = agent.run_turn(vec![text("go")], &mut observer);
            tokio::pin!(turn);
            tokio::select! {
                _ = &mut turn => panic!("the turn ended while sleep ran"),
                name = results.recv() => assert_eq!(name.as_deref(), Some("glob"), "the quick call's result comes first"),
            }
        }
        agent.settle();
        let results = &agent.messages.last().unwrap().content;
        assert_eq!((results[0]["tool_use_id"].as_str(), results[0]["content"].as_str()), (Some("q1"), Some("No files found")));
        assert_eq!(results[0]["is_error"], false, "the finished call's own result");
        assert_eq!((results[1]["tool_use_id"].as_str(), results[1]["content"].as_str()), (Some("s1"), Some(INTERRUPTED)));
        assert_eq!(results[2], text(INTERRUPTED));
    }

    #[test]
    fn interrupted_tool_calls_get_error_results() {
        let call = json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {}});
        let mut a = agent(vec![
            Message::user(vec![text("run it")]),
            Message { role: "assistant", content: vec![text("ok"), call], source: None },
        ]);
        a.repair_after_interrupt();
        assert_eq!(a.messages.len(), 3);
        assert_eq!(
            a.messages[2].content,
            vec![
                json!({"type": "tool_result", "tool_use_id": "t1", "content": INTERRUPTED, "is_error": true}),
                text(INTERRUPTED),
            ]
        );
    }

    #[test]
    fn server_calls_left_without_results_are_dropped() {
        let search = |id: &str| json!({"type": "server_tool_use", "id": id, "name": "web_search", "input": {}});
        let found = json!({"type": "web_search_tool_result", "tool_use_id": "s1", "content": []});
        let paused = Message { role: "assistant", content: vec![search("s1"), found.clone(), text("so"), search("s2")], source: None };
        let mut a = agent(vec![Message::user(vec![text("look it up")]), paused]);
        a.repair_after_interrupt();
        assert_eq!(a.messages[1].content, vec![search("s1"), found, text("so")], "the answered call stays");
        assert_eq!(a.messages.len(), 2, "no note: nothing was left unanswered for the user to see");

        // An ordinary round: the advisor's call and answer stay with the call.
        let advisor = json!({"type": "server_tool_use", "id": "a1", "name": "advisor", "input": {}});
        let advice = json!({"type": "advisor_tool_result", "tool_use_id": "a1", "content": {"type": "advisor_result", "text": "ok"}});
        let call = json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {}});
        let round = Message { role: "assistant", content: vec![advisor.clone(), advice.clone(), call.clone()], source: None };
        let mut a = agent(vec![Message::user(vec![text("run it")]), round]);
        a.context = Some((2, 1000));
        a.repair_after_interrupt();
        assert_eq!(a.messages[1].content, vec![advisor, advice, call]);
        assert_eq!(a.context, Some((2, 1000)), "nothing changed");
        assert_eq!(a.messages[2].content[0]["tool_use_id"], "t1");

        let thinking = json!({"type": "thinking", "thinking": "t", "signature": "x"});
        let only = Message { role: "assistant", content: vec![thinking, search("s3")], source: None };
        let mut a = agent(vec![Message::user(vec![text("q")]), Message { role: "assistant", content: vec![text("a")], source: None },
            Message::user(vec![text("look it up")]), only]);
        a.repair_after_error(2);
        assert_eq!(a.messages.len(), 2, "the message went, then the prompt it answered");
    }

    #[tokio::test]
    async fn a_paused_response_goes_on_before_what_arrived() {
        let search = json!({"type": "server_tool_use", "id": "s1", "name": "web_search", "input": {"query": "q"}});
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![search.clone()], "pause_turn", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
        let inbox = agent.inbox().clone();
        let mut notices = Notices::default();
        let turn = agent.run_turn(vec![text("go")], &mut notices);
        let pushed = async {
            requests.recv().await.unwrap();
            inbox.push("a note".into(), true);
        };
        let (result, ()) = tokio::join!(turn, pushed);
        result.unwrap();
        let second = requests.recv().await.unwrap();
        let sent = second["messages"].as_array().unwrap();
        assert_eq!(sent.last().unwrap()["role"], "assistant", "the paused response is sent last: {sent:?}");
        let third = requests.recv().await.unwrap();
        let last = third["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(last["content"].to_string().contains("a note"), "then the note: {last}");
    }

    #[tokio::test]
    async fn a_model_chosen_during_a_turn_is_used_from_the_next() {
        let (client, mut requests) = compact::tests::gateway(|_| (vec![text("done")], "end_turn", 100)).await;
        let mut agent = Agent::new(client.clone(), ToolRegistry::default(), "sys");
        *agent.switch_to().lock().unwrap() = Some(client.switch("mock/other").unwrap());
        assert_eq!(agent.model(), "mock/main", "not before a turn starts");
        agent.run_turn(vec![text("go")], &mut Notices::default()).await.unwrap();
        assert_eq!(requests.recv().await.unwrap()["model"], "other");
        assert_eq!(agent.model(), "mock/other");
    }

    #[derive(Default)]
    pub(crate) struct Notices(pub(crate) Vec<String>);

    impl Observer for Notices {
        fn on_text_delta(&mut self, _: &str) {}
        fn on_text_end(&mut self) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
        fn on_hook(&mut self, message: &str) {
            self.0.push(message.to_string());
        }
    }

    fn command(command: &str) -> Value {
        json!([{"hooks": [{"type": "command", "command": command}]}])
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn hooks_around_a_turn() {
        let _guard = crate::util::lock_cwd();
        use compact::tests::{gateway, texts};
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("stopped");
        let (client, mut requests) = gateway(|n| match n {
            0 => (vec![json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {"command": "rm -rf /"}})], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
        agent.set_hooks(crate::extensions::hooks::tests::hooks(json!({
            "SessionStart": command("echo on branch main"),
            "UserPromptSubmit": command("echo '{\"hookSpecificOutput\": {\"additionalContext\": \"ticket 42\"}}'"),
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo 'no rm' >&2; exit 2"}]}],
            // Sends the model back once, then lets it stop.
            "Stop": command(&format!("[ -e {0} ] && exit 0; touch {0}; echo 'run the tests' >&2; exit 2", marker.display())),
        })));
        let mut seen = Notices::default();
        agent.run_turn(vec![text("clean up")], &mut seen).await.unwrap();

        let first = requests.recv().await.unwrap();
        let prompt = texts(&first["messages"][0]);
        assert_eq!(prompt[0], "clean up");
        assert!(prompt[1].contains("ticket 42") && prompt[1].starts_with("<hook-feedback event=\"UserPromptSubmit\">"));
        assert!(prompt[2].contains("on branch main") && prompt[2].contains("SessionStart"));

        let second = requests.recv().await.unwrap();
        let result = &second["messages"][2]["content"][0];
        assert_eq!(result["is_error"], true);
        assert!(result["content"].as_str().unwrap().contains("The call was blocked: no rm"), "{result}");

        let third = requests.recv().await.unwrap();
        let feedback = texts(&third["messages"][4]);
        assert!(feedback[0].contains("run the tests") && feedback[0].contains("event=\"Stop\""), "{feedback:?}");
        assert!(requests.try_recv().is_err(), "the second stop is let through");
        assert_eq!(seen.0, ["Stop hook: run the tests"]);

        // The next turn is no new session.
        agent.run_turn(vec![text("thanks")], &mut seen).await.unwrap();
        let fourth = requests.recv().await.unwrap();
        let last = fourth["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(texts(&last).iter().all(|t| !t.contains("on branch main")), "{last}");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_blocked_prompt_is_not_sent() {
        let _guard = crate::util::lock_cwd();
        let (client, mut requests) = compact::tests::gateway(|_| (vec![text("hi")], "end_turn", 100)).await;
        let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
        agent.set_hooks(crate::extensions::hooks::tests::hooks(json!({"UserPromptSubmit": command("echo 'has a secret' >&2; exit 2")})));
        let error = agent.run_turn(vec![text("key=abc")], &mut Notices::default()).await.unwrap_err();
        assert!(error.to_string().contains("has a secret"), "{error}");
        assert!(agent.messages().is_empty());
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn the_conversation_is_saved_after_each_round_of_tool_calls() {
        let dir = tempfile::tempdir().unwrap();
        let rec = crate::session::Recorder::new(crate::session::Store::new(dir.path()), "/p".into());
        let call = json!({"type": "tool_use", "id": "t1", "name": "nothing", "input": {}});
        let (client, _requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![call.clone()], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
        agent.set_autosave(Some(rec.autosave()));
        agent.run_turn(vec![text("go")], &mut Notices::default()).await.unwrap();
        // Nothing saved the turn's end: what is there is the round's save.
        let (_, saved) = rec.store().load(&rec.meta().id).unwrap();
        assert_eq!(saved.len(), 3, "the prompt, the call and its result");
        assert_eq!(saved[2].content[0]["tool_use_id"], "t1");

        // What a crash then leaves goes on as a resumed conversation.
        let (client, mut requests) = compact::tests::gateway(|_| (vec![text("again")], "end_turn", 100)).await;
        let mut resumed = Agent::new(client, ToolRegistry::default(), "sys");
        resumed.restore(saved);
        resumed.run_turn(vec![text("go on")], &mut Notices::default()).await.unwrap();
        let sent = requests.recv().await.unwrap();
        assert_eq!(sent["messages"].as_array().unwrap().len(), 4, "the saved three, then the new prompt");
        assert_eq!(resumed.messages().last().unwrap().content, vec![text("again")]);
    }

    #[tokio::test]
    async fn tool_calls_run_when_a_gateway_gives_no_stop_reason_for_them() {
        for stop in ["", "end_turn", "stop_sequence"] {
            let call = json!({"type": "tool_use", "id": "t1", "name": "nothing", "input": {}});
            let (client, mut requests) = compact::tests::gateway(move |n| match n {
                0 => (vec![call.clone()], stop, 100),
                _ => (vec![text("done")], "end_turn", 100),
            })
            .await;
            let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
            let result = agent.run_turn(vec![text("go")], &mut Notices::default()).await;
            if stop == "stop_sequence" {
                assert!(result.unwrap_err().to_string().contains("were not run"));
                assert!(agent.messages.is_empty(), "no call is left without a result");
                continue;
            }
            result.unwrap();
            assert_eq!(agent.messages.last().unwrap().content, vec![text("done")], "{stop:?}");
            let _ = requests.recv().await;
            let second = requests.recv().await.unwrap();
            assert_eq!(second["messages"][2]["content"][0]["tool_use_id"], "t1", "the call's result was sent");
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn calls_may_name_parameters_as_claude_code_does() {
        let _guard = crate::util::lock_cwd();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "one\ntwo\n").unwrap();
        let call = json!({"type": "tool_use", "id": "t1", "name": "read", "input": {"file_path": file, "limit": "1"}});
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![call.clone()], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut agent = Agent::new(client, ToolRegistry::with_defaults(crate::tools::FileTracker::default()), "sys");
        agent.run_turn(vec![text("read it")], &mut Notices::default()).await.unwrap();
        let _ = requests.recv().await;
        let second = requests.recv().await.unwrap();
        let result = &second["messages"][2]["content"][0];
        assert_eq!(result["is_error"], false, "{result}");
        let content = result["content"].as_str().unwrap();
        assert!(content.contains("1\tone") && !content.contains("two"), "{content}");
        assert!(second["messages"][1]["content"][0]["input"]["file_path"].is_string(), "the history keeps the call as made");
    }

    #[tokio::test]
    async fn the_model_is_told_when_the_advisor_comes_and_goes() {
        let (client, mut requests) =
            compact::tests::gateway_with(json!({"advisor": true}), |_| (vec![text("ok")], "end_turn", 100)).await;
        let mut client = client.switch("mock/claude-sonnet-5-5").unwrap();
        client.set_advisor(Some("opus"));
        let mut agent = Agent::new(client.clone(), ToolRegistry::new(), "sys");
        let told = |request: &Value, index: usize| -> Vec<String> {
            let blocks = request["messages"][index]["content"].as_array().unwrap();
            blocks.iter().filter_map(|b| b["text"].as_str()).filter(|t| t.starts_with(ADVISOR_START)).map(String::from).collect()
        };
        agent.run_turn(vec![text("one")], &mut Notices::default()).await.unwrap();
        let first = requests.recv().await.unwrap();
        assert_eq!(told(&first, 0), [ADVISOR_ON], "{first}");
        agent.run_turn(vec![text("two")], &mut Notices::default()).await.unwrap();
        assert!(told(&requests.recv().await.unwrap(), 2).is_empty(), "told once");
        agent.set_client(client.without_advisor());
        agent.run_turn(vec![text("three")], &mut Notices::default()).await.unwrap();
        assert_eq!(told(&requests.recv().await.unwrap(), 4), [ADVISOR_OFF]);
        agent.set_client(client.clone());
        agent.clear();
        agent.run_turn(vec![], &mut Notices::default()).await.unwrap();
        assert!(requests.try_recv().is_err(), "a wake with nothing for the model sends nothing");
        agent.run_turn(vec![text("four")], &mut Notices::default()).await.unwrap();
        assert_eq!(told(&requests.recv().await.unwrap(), 0), [ADVISOR_ON], "a new conversation is told again");
        // Opus calls it well enough on its own; Haiku gets the docs' block of its own.
        agent.set_client(client.switch("mock/claude-opus-5-5").unwrap());
        agent.run_turn(vec![text("five")], &mut Notices::default()).await.unwrap();
        assert!(told(&requests.recv().await.unwrap(), 2).is_empty(), "nothing for Opus, and not that it is off");
        agent.set_client(client.switch("mock/claude-haiku-4-5").unwrap());
        agent.run_turn(vec![text("six")], &mut Notices::default()).await.unwrap();
        assert_eq!(told(&requests.recv().await.unwrap(), 4), [ADVISOR_HAIKU]);
    }

    #[tokio::test]
    async fn a_session_starts_with_a_snapshot_of_the_repository() {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| std::process::Command::new("git").args(args).current_dir(repo.path()).output().unwrap();
        git(&["init", "-q", "-b", "work"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "start"]);
        let (client, mut requests) = compact::tests::gateway(|_| (vec![text("ok")], "end_turn", 100)).await;
        let mut agent = Agent::new(client, ToolRegistry::new(), "sys");
        agent.set_git_status(true);
        let dir = Some(repo.path().to_path_buf());
        crate::tools::workdir::scope(dir.clone(), agent.run_turn(vec![text("hi")], &mut Notices::default())).await.unwrap();
        let first = requests.recv().await.unwrap();
        let blocks = first["messages"][0]["content"].as_array().unwrap().clone();
        assert!(is_added(&blocks[0]) && blocks[0]["text"].as_str().unwrap().contains("Current branch: work"), "{blocks:?}");
        assert_eq!(blocks.last().unwrap()["text"], "hi");
        crate::tools::workdir::scope(dir.clone(), agent.run_turn(vec![text("again")], &mut Notices::default())).await.unwrap();
        let second = requests.recv().await.unwrap();
        let later = &second["messages"][2]["content"];
        assert!(!later.as_array().unwrap().iter().any(|b| b["text"].as_str().is_some_and(|t| t.starts_with(GIT_STATUS_START))), "{later}");
        agent.clear();
        crate::tools::workdir::scope(dir, agent.run_turn(vec![text("fresh")], &mut Notices::default())).await.unwrap();
        let cleared = requests.recv().await.unwrap();
        assert!(is_added(&cleared["messages"][0]["content"][0]), "a cleared conversation starts a session too");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn calls_that_need_approval_ask_or_are_refused() {
        let _guard = crate::util::lock_cwd();
        use crate::security::permissions::{Answer, Asker, Mode, Permissions};
        use compact::tests::texts;
        let bash = |id: &str, command: &str| json!({"type": "tool_use", "id": id, "name": "bash", "input": {"command": command}});
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![bash("t1", "printf one"), bash("t2", "echo two")], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut agent = Agent::new(client, ToolRegistry::with_defaults(crate::tools::FileTracker::default()), "sys");
        let config = serde_json::from_value(json!({"defaultMode": "plan", "allow": ["Bash(echo two:*)"]})).unwrap();
        agent.set_permissions(Arc::new(Permissions::with_config(Arc::new(config))));
        agent.run_turn(vec![text("go")], &mut Notices::default()).await.unwrap();
        let first = requests.recv().await.unwrap();
        assert!(texts(&first["messages"][0]).iter().any(|t| t.starts_with("<permission-mode>Plan mode is on")), "the model is told");
        let results = &requests.recv().await.unwrap()["messages"][2]["content"];
        assert!(results[0]["content"].as_str().unwrap().contains("Plan mode is on"), "{results}");
        assert_eq!(results[1]["content"], "two\n", "an allow rule lets it run");

        struct Yes;
        #[async_trait::async_trait]
        impl Asker for Yes {
            async fn ask(&self, _: &crate::security::permissions::Request) -> Option<Answer> {
                Some(Answer::Allow)
            }
        }
        agent.permissions().set_mode(Mode::Default);
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![bash("t3", "printf three")], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        agent.set_client(client);
        agent.run_turn(vec![text("again")], &mut Notices::default()).await.unwrap();
        let first = requests.recv().await.unwrap();
        let last = first["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(texts(&last).iter().any(|t| t.starts_with("<permission-mode>Plan mode is off")), "{last}");
        let result = requests.recv().await.unwrap()["messages"].as_array().unwrap().last().unwrap()["content"][0].clone();
        assert!(result["content"].as_str().unwrap().contains("cannot be asked for here"), "no one to ask: {result}");
        agent.permissions().set_asker(Some(Arc::new(Yes)));
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![bash("t4", "printf 'four\\n'")], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        agent.set_client(client);
        agent.run_turn(vec![text("once more")], &mut Notices::default()).await.unwrap();
        let _ = requests.recv().await;
        let result = requests.recv().await.unwrap()["messages"].as_array().unwrap().last().unwrap()["content"][0].clone();
        assert_eq!(result["content"], "four\n", "the user said yes");
    }

    #[tokio::test]
    async fn code_search_then_exact_edit_without_read_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.rs");
        let source = include_str!("../web/tasks.rs");
        std::fs::write(&path, source).unwrap();
        let script = format!("await search('fn tool_images', {}, 1)", json!(path));
        let search = json!({"type":"tool_use","id":"s","name":"code","input":{"code":script}});
        let edit = json!({"type":"tool_use","id":"e","name":"edit","input":{
            "path":path, "old_string":"fn tool_images(", "new_string":"fn renamed_images("}});
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![search.clone()], "tool_use", 100),
            1 => (vec![edit.clone()], "tool_use", 200),
            _ => (vec![text("done")], "end_turn", 300),
        }).await;
        let files = crate::tools::FileTracker::default();
        let mut tools = ToolRegistry::with_defaults(files.clone());
        tools.register(crate::tools::code::CodeTool::new(&tools));
        let mut a = Agent::new(client, tools, "sys");
        a.run_turn(vec![text("rename the function")], &mut Notices::default()).await.unwrap();
        let first = requests.recv().await.unwrap();
        let tools = first["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "code"));
        assert!(!tools.iter().any(|t| matches!(t["name"].as_str(), Some("read" | "grep" | "glob"))));
        let second = requests.recv().await.unwrap();
        let result = &second["messages"][2]["content"][0];
        let snippet = result["content"].as_str().unwrap();
        assert!(snippet.contains("fn tool_images("), "{snippet}");
        let baseline = crate::tools::number_lines(source, 1, 2000).unwrap().len();
        println!("tasks.rs lookup: numbered file {baseline} bytes, search with context {} bytes", snippet.len());
        assert!(snippet.len() * 20 < baseline);
        let third = requests.recv().await.unwrap();
        assert_eq!(third["messages"][4]["content"][0]["is_error"], false, "{:?}", third["messages"][4]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source.replace("fn tool_images(", "fn renamed_images("));
        assert!(files.check_writable_whole(&path).is_err());
    }

    #[tokio::test]
    async fn script_error_restores_direct_discovery_for_the_turn() {
        let call = json!({"type":"tool_use","id":"c","name":"code","input":{"code":"throw Error('failed')"}});
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![call.clone()], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 200),
        }).await;
        let mut tools = ToolRegistry::with_defaults(Default::default());
        tools.register(crate::tools::code::CodeTool::new(&tools));
        let system = crate::prompt::main(&tools);
        let mut a = Agent::new(client, tools, system.clone());
        a.run_turn(vec![text("look")], &mut Notices::default()).await.unwrap();
        a.run_turn(vec![text("again")], &mut Notices::default()).await.unwrap();
        for direct in [false, true, false] {
            let request = requests.recv().await.unwrap();
            assert_eq!(compact::tests::system(&request), system, "fallback keeps the cached prefix");
            for name in ["read", "grep", "glob"] {
                assert_eq!(request["tools"].as_array().unwrap().iter().any(|t| t["name"] == name), direct);
            }
        }
    }

    #[tokio::test]
    async fn unseen_edits_respect_read_permissions_bulk_and_stale_checks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target");
        let original = "first\nsecond\n";
        let files = crate::tools::FileTracker::default();
        let mut a = agent(vec![]);
        a.tools = ToolRegistry::with_defaults(files.clone());
        for case in ["deny", "ask", "bulk", "whole", "ambiguous", "stale", "no-read"] {
            std::fs::write(&path, original).unwrap();
            let config = match case {
                "deny" => json!({"deny":["Read"]}),
                "ask" => json!({"ask":["Read"]}),
                _ => json!({}),
            };
            a.set_permissions(Arc::new(Permissions::with_config(Arc::new(serde_json::from_value(config).unwrap()))));
            if case == "stale" {
                files.record(&path);
                std::fs::write(&path, "first\nexternal\n").unwrap();
            }
            if case == "no-read" {
                files.retain(&[]);
                a.tools.retain(|t| t.name() != "read");
            }
            let before = std::fs::read(&path).unwrap();
            let old = match case { "whole" => original, "ambiguous" => "s", _ => "first" };
            let call = json!({"id":"e","name":"edit","input":{"path":path,"old_string":old,
                "new_string":"replacement","replace_all":case=="bulk"}});
            let (results, _) = a.run_calls(&[call], &HashMap::new(), &mut Notices::default()).await;
            assert_eq!(results[0]["is_error"], true, "{case}: {results:?}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_calls_a_code_script_makes_go_through_hooks_and_permissions() {
        let _guard = crate::util::lock_cwd();
        use crate::security::permissions::Permissions;
        let script = r#"
            const run = (command) => tools.bash({command}).then((out) => out.trim(), (e) => "refused: " + e.message);
            print(await run("printf one")); print(await run("echo two")); print(await run("echo rm"));
        "#;
        let call = json!({"type": "tool_use", "id": "c1", "name": "code", "input": {"code": script}});
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![call.clone()], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut tools = ToolRegistry::with_defaults(crate::tools::FileTracker::default());
        tools.register(crate::tools::code::CodeTool::new(&tools));
        let mut agent = Agent::new(client, tools, "sys");
        // Plan mode refuses `bash` unless a rule allows it; the script's own call runs.
        let config = serde_json::from_value(json!({"defaultMode": "plan", "allow": ["Bash(echo two:*)", "Bash(echo rm:*)"]})).unwrap();
        agent.set_permissions(Arc::new(Permissions::with_config(Arc::new(config))));
        agent.set_hooks(crate::extensions::hooks::tests::hooks(json!({
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "grep -q 'echo rm' && { echo 'no rm' >&2; exit 2; }; exit 0"}]}],
        })));
        agent.run_turn(vec![text("go")], &mut Notices::default()).await.unwrap();
        let _ = requests.recv().await;
        let result = &requests.recv().await.unwrap()["messages"][2]["content"][0];
        assert_eq!(result["is_error"], false, "{result}");
        let lines: Vec<&str> = result["content"].as_str().unwrap().lines().collect();
        assert!(lines[0].starts_with("refused: Plan mode is on"), "{lines:?}");
        assert_eq!(lines[1], "two");
        assert_eq!(lines[2..4], ["refused: <hook-feedback event=\"PreToolUse\">", "The call was blocked: no rm"]);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_calls_a_code_script_makes_are_shown_before_its_result() {
        let _guard = crate::util::lock_cwd();
        #[derive(Default)]
        struct Calls(Vec<String>);
        impl Observer for Calls {
            fn on_text_delta(&mut self, _: &str) {}
            fn on_text_end(&mut self) {}
            fn on_tool_call(&mut self, _: &str, _: &Value) {}
            fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
            fn on_tool_call_id(&mut self, id: &str, name: &str, input: &Value) {
                let shown = input.get("command").unwrap_or(&Value::Null);
                self.0.push(format!("call {} {name} {shown}", id.split('_').next().unwrap()));
            }
            fn on_tool_result_id(&mut self, id: &str, name: &str, output: &ToolOutput) {
                self.0.push(format!("result {} {name} {}", id.split('_').next().unwrap(), output.content.trim()));
            }
            fn on_hook(&mut self, message: &str) {
                self.0.push(format!("hook {message}"));
            }
        }
        let script = "const a = await tools.bash({command: 'echo one'}); await tools.bash({command: 'echo two'}); a";
        let call = json!({"type": "tool_use", "id": "c1", "name": "code", "input": {"code": script}});
        let (client, _requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![call.clone()], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut tools = ToolRegistry::with_defaults(crate::tools::FileTracker::default());
        tools.register(crate::tools::code::CodeTool::new(&tools));
        let mut agent = Agent::new(client, tools, "sys");
        agent.set_hooks(crate::extensions::hooks::tests::hooks(json!({
            "PostToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo '{\"systemMessage\": \"seen\"}'"}]}],
        })));
        let mut seen = Calls::default();
        agent.run_turn(vec![text("go")], &mut seen).await.unwrap();
        assert_eq!(&seen.0[..], [
            "call c1 code null",
            "call code bash \"echo one\"",
            "result code bash one",
            "hook seen",
            "call code bash \"echo two\"",
            "result code bash two",
            "hook seen",
            "result c1 code one",
        ]);
        // A call under way when the script times out is shown cancelled.
        let script = "await tools.bash({command: 'sleep 5'})";
        let call = json!({"type": "tool_use", "id": "c2", "name": "code", "input": {"code": script, "timeout_ms": 500}});
        let (client, _requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![call.clone()], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        agent.set_client(client);
        seen.0.clear();
        agent.run_turn(vec![text("go")], &mut seen).await.unwrap();
        assert_eq!(&seen.0[1..], [
            "call code bash \"sleep 5\"",
            "result code bash Cancelled: the script ended before this call did.",
            "result c2 code The script was stopped: it ran past its timeout of 500 ms.",
        ]);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_hook_stopping_a_code_scripts_call_stops_the_turn() {
        let _guard = crate::util::lock_cwd();
        let script = "await tools.bash({command: 'echo one'}); print('not reached');";
        let call = json!({"type": "tool_use", "id": "c1", "name": "code", "input": {"code": script}});
        let (client, mut requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![call.clone()], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let mut tools = ToolRegistry::with_defaults(crate::tools::FileTracker::default());
        tools.register(crate::tools::code::CodeTool::new(&tools));
        let mut agent = Agent::new(client, tools, "sys");
        agent.set_hooks(crate::extensions::hooks::tests::hooks(json!({
            "PostToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo '{\"continue\": false, \"stopReason\": \"enough\"}'"}]}],
        })));
        let mut seen = Notices::default();
        agent.run_turn(vec![text("go")], &mut seen).await.unwrap();
        let _ = requests.recv().await;
        assert!(requests.try_recv().is_err(), "no request after the hook stopped the turn");
        let last = agent.messages().last().unwrap().content.clone();
        assert!(last[0]["content"].as_str().unwrap().contains("The script was stopped: a hook stopped the turn"), "{last:?}");
        assert!(seen.0.iter().any(|m| m.contains("A hook stopped the turn: enough")), "{:?}", seen.0);
    }

    #[tokio::test]
    async fn model_questions_wait_then_send_the_answer_in_the_same_turn() {
        use crate::security::permissions::{Asker, Mode};
        use crate::tools::question::{Request, Answer};
        struct Frontend(tokio::sync::mpsc::UnboundedSender<tokio::sync::oneshot::Sender<Answer>>);
        #[async_trait::async_trait]
        impl Asker for Frontend {
            async fn ask(&self, _: &crate::security::permissions::Request) -> Option<crate::security::permissions::Answer> {
                panic!("a question needs no permission approval");
            }
            async fn question(&self, request: &Request, _: Option<&str>) -> Option<Answer> {
                assert_eq!(request.question, "Which approach?");
                let (tx, rx) = tokio::sync::oneshot::channel();
                self.0.send(tx).unwrap();
                rx.await.ok()
            }
        }
        for mode in [Mode::BypassPermissions, Mode::Plan] {
            let (client, mut requests) = compact::tests::gateway(|n| match n {
                0 => (vec![json!({"type": "tool_use", "id": "q1", "name": "ask_user_question", "input": {
                    "question": "Which approach?", "options": [{"label": "A", "description": "small"}, {"label": "B", "description": "large"}]
                }})], "tool_use", 100),
                _ => (vec![text("continued with B")], "end_turn", 100),
            }).await;
            let mut agent = Agent::new(client, ToolRegistry::with_defaults(crate::tools::FileTracker::default()), "sys");
            agent.permissions().set_mode(mode);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            agent.permissions().set_asker(Some(Arc::new(Frontend(tx))));
            let running = tokio::spawn(async move {
                agent.run_turn(vec![text("choose")], &mut Notices::default()).await.unwrap();
                agent
            });
            let answer = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            requests.recv().await.unwrap();
            assert!(requests.try_recv().is_err(), "no next model request while waiting for the user");
            answer.send(Answer::Selected { index: 1 }).unwrap();
            let agent = running.await.unwrap();
            let next = requests.recv().await.unwrap();
            let result = next["messages"].as_array().unwrap().last().unwrap()["content"][0].clone();
            assert_eq!(result["tool_use_id"], "q1");
            let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
            assert_eq!(result["answer"], "B");
            assert_eq!(agent.last_text(0), "continued with B");
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn prompt_hooks_see_a_command_as_typed() {
        let _guard = crate::util::lock_cwd();
        let (client, _requests) = compact::tests::gateway(|_| (vec![text("hi")], "end_turn", 100)).await;
        let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
        let hook = r#"grep -q '"prompt":"/review src"' && { echo 'typed' >&2; exit 2; }; exit 0"#;
        agent.set_hooks(crate::extensions::hooks::tests::hooks(json!({"UserPromptSubmit": command(hook)})));
        agent.set_prompt_label("/review src");
        let error = agent.run_turn(vec![text("Review the code in src ...")], &mut Notices::default()).await;
        assert!(error.unwrap_err().to_string().contains("typed"));
        agent.run_turn(vec![text("plain")], &mut Notices::default()).await.unwrap();
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn rewinds_to_before_a_prompt() {
        let _guard = crate::util::lock_cwd();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "v0").unwrap();
        let path = file.display().to_string();
        let write = move |content: &str| {
            json!({"type": "tool_use", "id": content, "name": "write", "input": {"path": path, "content": content}})
        };
        let (client, _requests) = compact::tests::gateway(move |n| match n {
            0 => (vec![write("v1")], "tool_use", 100),
            2 => (vec![write("v2")], "tool_use", 100),
            _ => (vec![text("done")], "end_turn", 100),
        })
        .await;
        let files = crate::tools::FileTracker::default();
        files.record(&file);
        let mut agent = Agent::new(client, ToolRegistry::with_defaults(files.clone()), "sys");
        agent.set_prompt_label("/first");
        agent.run_turn(vec![text("one")], &mut Notices::default()).await.unwrap();
        agent.run_turn(vec![text("two")], &mut Notices::default()).await.unwrap();
        let listed: Vec<(usize, String)> =
            agent.file_history().checkpoints().into_iter().map(|c| (c.message, c.prompt)).collect();
        assert_eq!(listed, [(0, "/first".to_string()), (4, "two".to_string())]);

        crate::session::checkpoint::restore(&agent.file_history().changes(4).unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v1");
        assert_eq!(agent.rewind(4).as_deref(), Some("two"));
        assert_eq!(agent.messages().len(), 4);
        assert_eq!(agent.file_history().checkpoints().len(), 1);
        assert!(agent.rewind(4).is_none(), "gone with its messages");
        assert!(files.check_writable(&file).is_err(), "the model must read the file again");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn subagent_start_and_session_end() {
        let _guard = crate::util::lock_cwd();
        let dir = tempfile::tempdir().unwrap();
        let ended = dir.path().join("ended");
        let (client, mut requests) = compact::tests::gateway(|_| (vec![text("ok")], "end_turn", 100)).await;
        let hooks = crate::extensions::hooks::tests::hooks(json!({
            "SubagentStart": command("echo only read files"),
            "SessionEnd": command(&format!("cat >> {}", ended.display())),
        }));

        let mut sub = Agent::new(client.clone(), ToolRegistry::default(), "sys");
        sub.set_hooks(hooks.for_subagent("a1", "explore"));
        sub.run_turn(vec![text("find it")], &mut Notices::default()).await.unwrap();
        let first = requests.recv().await.unwrap();
        let sent = compact::tests::texts(&first["messages"][0]);
        assert!(sent[1].contains("only read files") && sent[1].contains("SubagentStart"), "{sent:?}");
        sub.run_turn(vec![text("and more")], &mut Notices::default()).await.unwrap();
        let second = requests.recv().await.unwrap();
        assert_eq!(compact::tests::texts(&second["messages"][2]), ["and more"], "only before its first run");
        sub.end_session("other").await;
        assert!(!ended.exists(), "subagents have no session");

        let mut agent = Agent::new(client, ToolRegistry::default(), "sys");
        agent.set_hooks(hooks);
        agent.end_session("clear").await;
        assert!(!ended.exists(), "no session started yet");
        agent.run_turn(vec![text("hi")], &mut Notices::default()).await.unwrap();
        agent.end_session("clear").await;
        agent.end_session("clear").await;
        agent.clear();
        agent.run_turn(vec![text("again")], &mut Notices::default()).await.unwrap();
        agent.end_session("prompt_input_exit").await;
        let reasons: Vec<String> = std::fs::read_to_string(&ended)
            .unwrap()
            .split_inclusive('}')
            .map(|j| serde_json::from_str::<Value>(j).unwrap()["reason"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(reasons, ["clear", "prompt_input_exit"]);
    }
}
