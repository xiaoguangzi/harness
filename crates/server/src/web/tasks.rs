//! Tasks: agent conversations that run in the background of the web server.
//!
//! Each task owns an [`Agent`] and an append-only event log. Turns run on a
//! spawned tokio task; every observer callback becomes an event that is
//! appended to the log and broadcast to live subscribers, so a browser can
//! replay a task from any point and then follow it.

mod log;
mod replay;
use log::{EventLog, MAX_DONE_LOG_BYTES, MAX_DONE_LOG_EVENTS, MAX_LOG_EVENTS, Sequenced};

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::task::AbortHandle;

use crate::agent::{Agent, Inbox, Observer, UsageLog};
use crate::extensions::hooks::{Event, Hooks};
use crate::extensions::skills::Skill;
use crate::llm::{Client, Effort};
use crate::protocol;
use crate::security::permissions::{Answer, Asker, Request};
use crate::session::{self, Recorder, Store, checkpoint::Checkpoint};
use crate::subagent::worktree::Worktree;
use crate::subagent::{AgentDef, Forks, Subagents};
use crate::tools::shells::Shells;
use crate::tools::{BrowserMode, FileTracker, ToolOutput};
use harness_core::runtime::{Delivery, Identity, Runtime};

/// Tool results are cut to this many bytes in events; the model still gets
/// the full result.
const MAX_EVENT_RESULT_BYTES: usize = 20_000;
/// How long a task waits idle after a turn before Notification hooks hear
/// that it does.
const IDLE_NOTICE: Duration = Duration::from_secs(60);

/// Seconds since the Unix epoch, for the UI's timestamps.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How full the context window is, as the UI shows it.
fn context_json(used: u64, window: u64) -> Value {
    serde_json::to_value(protocol::Context::new(used, window)).expect("context serializes")
}

fn context_event(used: u64, window: u64) -> Value {
    protocol::context(used, window)
}

/// Token counts across every model this task and its subagents used, as
/// the UI's usage popover shows them.
fn usage_json(log: &UsageLog) -> Value {
    let mut totals = crate::llm::Usage::default();
    let mut requests = 0u64;
    let (mut user_images, mut tool_images) = (0u64, 0u64);
    let (mut media_bytes, mut wire_bytes) = (0u64, 0u64);
    for (_, entry) in log.models() {
        requests += entry.requests;
        totals.input_tokens += entry.usage.input_tokens;
        totals.cache_read_tokens += entry.usage.cache_read_tokens;
        totals.cache_write_tokens += entry.usage.cache_write_tokens;
        totals.output_tokens += entry.usage.output_tokens;
        user_images += entry.user_images;
        tool_images += entry.tool_images;
        media_bytes += entry.media_bytes;
        wire_bytes += entry.wire_bytes;
    }
    json!({
        "requests": requests,
        "input_tokens": totals.input_tokens,
        "cache_read_tokens": totals.cache_read_tokens,
        "cache_write_tokens": totals.cache_write_tokens,
        "output_tokens": totals.output_tokens,
        "images": user_images + tool_images,
        "user_images": user_images,
        "tool_images": tool_images,
        "media_bytes": media_bytes,
        "wire_bytes": wire_bytes,
    })
}

/// Drops every elapsed time from a snapshot, including nested subagent
/// runtimes, so a timer tick or a poll does not look like a state change.
fn strip_elapsed(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("elapsed_ms");
            for child in object.values_mut() {
                strip_elapsed(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_elapsed(item);
            }
        }
        _ => {}
    }
}

/// A runtime snapshot without elapsed times, so a timer tick or a poll does
/// not look like a state change.
fn runtime_signature(snapshot: &Value) -> String {
    let mut value = snapshot.clone();
    strip_elapsed(&mut value);
    value.to_string()
}

fn collect_activity(snapshot: &Value, prefix: &str, parts: &mut Vec<String>) {
    if let Some(calls) = snapshot.get("calls").and_then(Value::as_array) {
        for call in calls {
            parts.push(format!(
                "{prefix}call:{}:{}",
                call["id"],
                call["tool"].as_str().unwrap_or_default()
            ));
        }
    }
    if let Some(processes) = snapshot.get("processes").and_then(Value::as_array) {
        for process in processes {
            parts.push(format!(
                "{prefix}process:{}",
                process["id"].as_str().unwrap_or_default()
            ));
        }
    }
    if let Some(tasks) = snapshot.get("tasks").and_then(Value::as_array) {
        for task in tasks {
            parts.push(format!(
                "{prefix}task:{}",
                task["id"].as_str().unwrap_or_default()
            ));
        }
    }
    if let Some(agents) = snapshot.get("agents").and_then(Value::as_array) {
        for agent in agents {
            let id = agent["id"].as_str().unwrap_or_default();
            parts.push(format!("{prefix}agent:{id}"));
            if let Some(runtime) = agent.get("runtime") {
                collect_activity(runtime, &format!("{prefix}agent:{id}/"), parts);
            }
        }
    }
}

/// Which calls, background processes, MCP tasks and subagent runtimes exist
/// right now. A change here refreshes status events even when the wait reason
/// stays the same.
fn runtime_activity(snapshot: &Value) -> String {
    let mut parts = Vec::new();
    collect_activity(snapshot, "", &mut parts);
    parts.join("|")
}

/// The same immutable frames as the SSE log, in publication order. Flush
/// frequently during a turn; a failed write must leave the batch retryable.
#[derive(Default)]
struct TrajectoryBuffer {
    events: VecDeque<Arc<str>>,
}

impl TrajectoryBuffer {
    fn snapshot(&self) -> Vec<Value> {
        self.events
            .iter()
            .filter_map(|data| serde_json::from_str(data).ok())
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    Idle,
    Running,
    Waiting,
    Error,
    Cancelled,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Idle => "idle",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Error => "error",
            Status::Cancelled => "cancelled",
        }
    }
}

/// What a task runs in the background.
pub enum Work {
    /// A turn on these user message contents; empty for what waits in the
    /// inbox.
    Turn(Vec<Value>),
    /// Explicit /chrome or /browser, scoped to this turn even on cancellation.
    Browser(Vec<Value>, Box<crate::tools::ToolRegistry>),
    /// Compacting the conversation (`/compact`), with what to focus on.
    Compact(Option<String>),
    /// Render inside the task so a permission event can be answered over SSE.
    Skill(Box<Skill>, String, Vec<Value>),
}

impl Work {
    fn browser(&self) -> BrowserMode {
        match self {
            Work::Browser(_, tools) if tools.get("browser").is_some() => BrowserMode::Builtin,
            Work::Browser(..) => BrowserMode::Chrome,
            _ => BrowserMode::Auto,
        }
    }
}

struct Meta {
    status: Status,
    interrupted: bool,
    /// Whether the running turn is summarizing the conversation right now.
    compacting: bool,
    model: String,
    /// The session effort override the UI set, as `/effort` does; `None`
    /// follows the configuration.
    effort: Option<String>,
    /// The subagent model the task's client resolves to, as `/model` shows.
    subagent_model: Option<String>,
    /// How full the context window is: the next request's tokens and the
    /// window's size.
    context_used: u64,
    context_window: u64,
    turns: usize,
    /// When the task's current active stretch began, as Unix seconds. It
    /// stays set while waiting and is cleared when the task finishes,
    /// fails or is cancelled.
    started: Option<u64>,
    /// How long the last finished active stretch took, in seconds.
    elapsed: u64,
    handle: Option<AbortHandle>,
    /// An explicit request can narrow the browser set until this turn ends.
    active_browser: BrowserMode,
    /// Whether finishing this work is worth a desktop notification (compaction is not a turn).
    notify: bool,
}

pub struct Task {
    pub id: u64,
    /// The sidebar title. Kept behind a lock because automatic naming can
    /// finish while a turn runs.
    title: Mutex<String>,
    /// The subagent type the task was dispatched to; `None` for the main agent.
    pub def: Option<AgentDef>,
    /// Files this task's agent has read, for its `write` tool.
    pub files: FileTracker,
    created: u64,
    pub agent: tokio::sync::Mutex<Agent>,
    /// Shared with the agent, so usage totals can be read while a turn holds
    /// the agent lock.
    usage: Arc<UsageLog>,
    pub history: Arc<crate::session::checkpoint::FileHistory>,
    /// The agent's subagents and inbox, reachable while a turn holds the agent.
    pub subagents: Arc<Subagents>,
    pub(super) shells: Arc<Shells>,
    pub(super) runtime: Arc<Runtime>,
    inbox: Arc<Inbox>,
    /// Serialize queue display events with transcript delivery.
    publishing: Mutex<()>,
    pub(super) forks: Forks,
    pub browser_mode: Mutex<BrowserMode>,
    /// The agent's hooks, for telling them the task waits.
    hooks: Hooks,
    meta: Mutex<Meta>,
    log: Mutex<EventLog>,
    /// Serialized trajectory events not yet written to the session's
    /// trajectory store. Drained at task save and finish, so the in-memory
    /// replay log can still trim freely.
    trajectory: Mutex<TrajectoryBuffer>,
    tx: broadcast::Sender<Sequenced>,
    /// The agent's permissions, which the UI's mode menu changes.
    pub permissions: Arc<crate::security::permissions::Permissions>,
    /// Calls waiting for the user's approval, by question id.
    questions: Mutex<std::collections::BTreeMap<u64, tokio::sync::oneshot::Sender<Answer>>>,
    user_questions: Mutex<std::collections::BTreeMap<u64, PendingQuestion>>,
    next_question: std::sync::atomic::AtomicU64,
    /// Where the conversation is saved, as the REPL's are; `None` without
    /// a home directory.
    recorder: Mutex<Option<Recorder>>,
    /// Published artifacts, for replaying their cards beside the turn that
    /// produced them when a saved conversation is reopened.
    archive: Option<Arc<super::artifacts::Archive>>,
    /// The git worktree a task started with `worktree: true` works in.
    pub(super) worktree: Option<Worktree>,
    /// Prospective-writer signal held while the task writes in the main
    /// checkout; released when the task ends or enters a worktree.
    _intent: Option<crate::tools::scheduling::WriteIntent>,
    /// Where the session_* tools find the task that owns them.
    pub session_scope: Arc<super::sessions::Scope>,
    /// A project coordinator: it dispatches sessions rather than doing work.
    pub orchestrator: bool,
    /// The session that created this one with `session_create`, if any: its
    /// finished turns report back to that session's inbox.
    parent: Mutex<Option<Weak<Task>>>,
    /// Whether the agent's conversation was dropped after finishing; the
    /// saved session reloads it on demand.
    unloaded: AtomicBool,
    snapshot_failed: AtomicBool,
    /// The last reply cached for finished tasks whose conversation is
    /// unloaded, so overview polling does not reload every conversation.
    last_reply: Mutex<String>,
    /// Last runtime snapshot signature pushed to the event stream, so an
    /// unchanged poll does not repeat an event.
    last_runtime: Mutex<String>,
    /// Last serialized wait summary pushed, to emit a status event only when
    /// the wait reason, resource or holder changes.
    last_wait: Mutex<String>,
    /// Last set of running calls and background processes.
    last_activity: Mutex<String>,
}

/// The text blocks of a user message, joined; `None` when it has none.
pub fn user_text(blocks: &[Value]) -> Option<String> {
    let text: String = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The image and PDF blocks among `blocks`, for a UI that can preview them
/// beside tool results and user messages without exposing them as text.
pub fn media_blocks<'a>(blocks: impl Iterator<Item = &'a Value>) -> Vec<Value> {
    blocks
        .filter(|b| matches!(b["type"].as_str(), Some("image" | "document")))
        .map(|b| json!({"type": b["type"], "source": b["source"], "title": b["title"]}))
        .collect()
}

/// The image and PDF blocks in a tool result, such as browser screenshots.
fn tool_images(content: &Value) -> Vec<Value> {
    media_blocks(content.as_array().into_iter().flatten())
}

/// A `tool_call` event; `id` is present only when the call has one.
fn tool_call_event(id: Option<&str>, name: &str, input: &Value) -> Value {
    serde_json::to_value(protocol::ToolCall::new(id, name, input)).expect("tool call serializes")
}

/// A `tool_result` event, its content cut to `MAX_EVENT_RESULT_BYTES`.
fn tool_result_event(
    id: Option<&str>,
    name: &str,
    content: &str,
    images: Vec<Value>,
    is_error: bool,
) -> Value {
    let content = crate::tools::truncate(content, MAX_EVENT_RESULT_BYTES);
    serde_json::to_value(protocol::ToolResult::new(
        id,
        name,
        &content,
        Some(&images),
        is_error,
    ))
    .expect("tool result serializes")
}

/// A `user` event for a message the user sent. `turn` is its zero-based
/// position among user-message boundaries, or `None` when the event is local
/// only. The numbers tell the UI which prompt a reply can be forked after.
pub(super) fn user_event(
    text: &str,
    attachments: Vec<String>,
    warnings: Vec<String>,
    images: Vec<Value>,
    turn: Option<usize>,
    at: Option<u64>,
) -> Value {
    let mut event = protocol::UserMessage::new(text, attachments, warnings, images).with_turn(turn);
    event.at = at;
    serde_json::to_value(event).expect("user message serializes")
}

// Older sessions and forks can have only the agent's local timestamp block.
// Its explicit offset matters if the session was written in another time zone.
fn prompt_time(message: &crate::llm::Message) -> Option<u64> {
    if let Some(at) = message.at {
        return Some(at);
    }
    let stamp = message
        .content
        .iter()
        .find(|b| crate::agent::is_timestamp(b))?;
    let local = stamp["text"]
        .as_str()?
        .strip_prefix(crate::agent::TIMESTAMP_START)?
        .strip_suffix("</timestamp>")?;
    let date = chrono::DateTime::parse_from_str(local, "%Y-%m-%d %H:%M:%S %:z").ok()?;
    date.timestamp().try_into().ok()
}

/// The text shown as the user prompt for `message`, if it is a real
/// user-message boundary (not a tool result, compaction summary or startup
/// notice). Shared by history replay, live turn numbering and fork cuts so
/// all three agree on what a turn is.
fn user_prompt(message: &crate::llm::Message) -> Option<&str> {
    if message.role != "user"
        || message.content.iter().any(|b| b["type"] == "tool_result")
        || crate::agent::is_compacted(message)
    {
        return None;
    }
    message
        .content
        .iter()
        .rev()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .find(|t| !t.starts_with('<') && *t != crate::agent::INTERRUPTED)
}

/// The number of real user prompts in a conversation.
pub(super) fn user_prompt_count(messages: &[crate::llm::Message]) -> usize {
    messages.iter().filter(|m| user_prompt(m).is_some()).count()
}

/// The message index for the zero-based user prompt `turn` in a saved or
/// current conversation. Indexes match `history_events`'s prompt boundaries;
/// `None` means there are not that many user prompts.
pub(super) fn user_prompt_message(messages: &[crate::llm::Message], turn: usize) -> Option<usize> {
    messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| user_prompt(message).map(|_| index))
        .nth(turn)
}

/// The events that show `messages`, a conversation saved or rewound, as the
/// live ones showed it.
fn history_events(
    messages: &[crate::llm::Message],
    reviews: &BTreeMap<usize, Value>,
    artifacts: &[super::artifacts::Artifact],
) -> Vec<Value> {
    // Artifacts whose publishing call is still in the conversation. Each is
    // emitted just before the tool result that reports its id, beside the
    // turn that produced it.
    let mut pending: Vec<&super::artifacts::Artifact> = artifacts.iter().collect();
    let mut events = Vec::new();
    // User-message rows are numbered as the UI sees them: only real prompt
    // boundaries, not tool results or compaction/startup notices. The number
    // names a fork cut: the messages up to the end of this prompt's reply.
    let mut turn = 0usize;
    for (index, message) in messages.iter().enumerate() {
        if let Some(review) = reviews.get(&index) {
            events.push(review.clone());
        }
        if crate::agent::is_compacted(message) {
            events.push(
                crate::agent::Compaction::saved(message)
                    .map(|report| report.event())
                    .unwrap_or_else(|| json!({"type": "note", "text": "✻ 会话在这里压缩过"})),
            );
            continue;
        }
        if message.role == "user" {
            if message.content.iter().any(|b| b["type"] == "tool_result") {
                // Part of the running prompt, so without a number.
                for text in crate::agent::sent_while_working(message) {
                    events.push(user_event(
                        text,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        None,
                        None,
                    ));
                }
                continue;
            }
            if let Some(prompt) = user_prompt(message) {
                let images = media_blocks(message.content.iter());
                events.push(user_event(
                    prompt,
                    Vec::new(),
                    Vec::new(),
                    images,
                    Some(turn),
                    prompt_time(message),
                ));
                turn += 1;
            }
            continue;
        }
        // A result belongs to the preceding assistant request. A dangling
        // call must never consume a later round's result with the same id.
        let mut results: HashMap<&str, VecDeque<&Value>> = HashMap::new();
        for block in messages[index + 1..]
            .iter()
            .take_while(|m| {
                m.role == "user" && m.content.iter().any(|b| b["type"] == "tool_result")
            })
            .flat_map(|m| &m.content)
        {
            if block["type"] == "tool_result" {
                results
                    .entry(block["tool_use_id"].as_str().unwrap_or_default())
                    .or_default()
                    .push_back(block);
            }
        }
        for block in &message.content {
            match block["type"].as_str() {
                // Only provider-visible text, never signatures, redacted blocks or encrypted data.
                Some("thinking") | Some("openai_reasoning") => {
                    let text = crate::llm::reasoning_text(block);
                    if !text.trim().is_empty() {
                        events.push(
                            serde_json::to_value(protocol::Thinking::complete(&text)).unwrap(),
                        );
                    }
                }
                Some("text") => {
                    events.push(
                        serde_json::to_value(protocol::Text::text(
                            block["text"].as_str().unwrap_or_default(),
                        ))
                        .unwrap(),
                    );
                    events.push(protocol::text_end(message.at));
                }
                Some("tool_use") => {
                    let (id, name) = (
                        block["id"].as_str().unwrap_or_default(),
                        block["name"].as_str().unwrap_or_default(),
                    );
                    events.push(tool_call_event(Some(id), name, &block["input"]));
                    if let Some(result) = results.get_mut(id).and_then(VecDeque::pop_front) {
                        // A model-protocol placeholder leaves the observed call
                        // unfinished. It is not a failed execution result.
                        if result["is_error"] == true
                            && result["content"] == crate::agent::MISSING_RESULT
                        {
                            continue;
                        }
                        let text = crate::tools::result_text(&result["content"]);
                        while let Some(index) =
                            pending.iter().position(|item| text.contains(&item.id))
                        {
                            let item = pending.remove(index);
                            events.push(json!({"type": "artifact.published", "artifact": item}));
                        }
                        let images = tool_images(&result["content"]);
                        events.push(tool_result_event(
                            Some(id),
                            name,
                            &text,
                            images,
                            result["is_error"] == true,
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    // Published without a recorded tool call (e.g. from the workspace panel)
    // or whose call was compacted away stay at the end of the transcript.
    for item in pending {
        events.push(json!({"type": "artifact.published", "artifact": item}));
    }
    if let Some(review) = reviews.get(&messages.len()) {
        events.push(review.clone());
    }
    events
}

/// Asks about a task's tool calls in the browser: a `permission` event in
/// the task's log, answered through `answer`.
struct WebAsker(Weak<Task>);

struct PendingQuestion {
    request: crate::tools::question::Request,
    answer: tokio::sync::oneshot::Sender<crate::tools::question::Answer>,
}

#[async_trait::async_trait]
impl Asker for WebAsker {
    async fn question(
        &self,
        request: &crate::tools::question::Request,
        agent: Option<&str>,
    ) -> Option<crate::tools::question::Answer> {
        let task = self.0.upgrade()?;
        let id = task
            .next_question
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        task.user_questions.lock().unwrap().insert(
            id,
            PendingQuestion {
                request: request.clone(),
                answer: tx,
            },
        );
        task.push(json!({"type": "user_question", "id": id, "request": request, "agent": agent}));
        task.notify_desktop("question", &request.question, 0, Some(id));
        drop(task);
        struct Forget(Weak<Task>, u64);
        impl Drop for Forget {
            fn drop(&mut self) {
                if let Some(task) = self.0.upgrade()
                    && task
                        .user_questions
                        .lock()
                        .unwrap()
                        .remove(&self.1)
                        .is_some()
                {
                    task.push(json!({"type": "user_question_answered", "id": self.1, "status": "dropped"}));
                }
            }
        }
        let _forget = Forget(self.0.clone(), id);
        rx.await.ok()
    }

    async fn ask(&self, request: &Request) -> Option<Answer> {
        let task = self.0.upgrade()?;
        let id = task
            .next_question
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        task.questions.lock().unwrap().insert(id, tx);
        task.push(json!({
            "type": "permission",
            "id": id,
            "tool": request.tool,
            "input": request.input,
            "reason": request.reason,
            "suggestion": request.suggestions.join(", "),
            "agent": request.agent,
        }));
        let body = if request.reason.trim().is_empty() {
            request.tool.clone()
        } else {
            format!("{}：{}", request.tool, request.reason)
        };
        task.notify_desktop("permission", &body, 0, Some(id));
        drop(task);
        // Unanswered when the call is dropped: the question goes.
        struct Forget(Weak<Task>, u64);
        impl Drop for Forget {
            fn drop(&mut self) {
                if let Some(task) = self.0.upgrade()
                    && task.questions.lock().unwrap().remove(&self.1).is_some()
                {
                    task.push(
                        json!({"type": "permission_answered", "id": self.1, "answer": "dropped"}),
                    );
                }
            }
        }
        let _forget = Forget(self.0.clone(), id);
        rx.await.ok()
    }
}

impl Task {
    /// A task for `agent`. Its subagents' progress goes to the task's log,
    /// and a background subagent's report starts a turn when none runs.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u64,
        title: String,
        def: Option<AgentDef>,
        files: FileTracker,
        agent: Agent,
        forks: Forks,
        worktree: Option<Worktree>,
        intent: Option<crate::tools::scheduling::WriteIntent>,
        store: Option<Store>,
        browser_mode: BrowserMode,
        archive: Option<Arc<super::artifacts::Archive>>,
        orchestrator: bool,
        session_scope: Arc<super::sessions::Scope>,
    ) -> Arc<Self> {
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let recorder = store.map(|store| Recorder::new(store, cwd));
        if let Some(rec) = &recorder {
            rec.set_orchestrator(orchestrator);
        }
        Self::recording(
            id,
            title,
            def,
            files,
            agent,
            forks,
            recorder,
            worktree,
            intent,
            browser_mode,
            archive,
            orchestrator,
            session_scope,
        )
    }

    /// A task for `agent` that goes on with the saved conversation `meta`,
    /// which `agent` holds.
    pub fn resumed(
        id: u64,
        files: FileTracker,
        agent: Agent,
        forks: Forks,
        store: Store,
        meta: session::Meta,
        worktree: Option<Worktree>,
        browser_mode: BrowserMode,
        archive: Option<Arc<super::artifacts::Archive>>,
        session_scope: Arc<super::sessions::Scope>,
    ) -> Arc<Self> {
        let mut meta = meta;
        meta.system = Some(agent.system().to_owned());
        let orchestrator = meta.orchestrator;
        let interrupted = meta.interrupted;
        let title = if meta.title.is_empty() {
            "(untitled)".to_string()
        } else {
            meta.title.clone()
        };
        let elapsed = meta.elapsed;
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let recorder = Recorder::new(store, cwd);
        recorder.resume(meta);
        let task = Self::recording(
            id,
            title,
            None,
            files,
            agent,
            forks,
            Some(recorder),
            worktree,
            None,
            browser_mode,
            archive,
            orchestrator,
            session_scope,
        );
        if let Err(e) = task.subagents.resume() {
            task.push(
                json!({"type": "hook", "message": format!("its subagents were not loaded: {e:#}")}),
            );
        }
        {
            let mut meta = task.meta.lock().unwrap();
            meta.interrupted = interrupted;
            meta.turns = 0;
            meta.elapsed = elapsed;
        }
        task
    }

    #[allow(clippy::too_many_arguments)]
    fn recording(
        id: u64,
        title: String,
        def: Option<AgentDef>,
        files: FileTracker,
        mut agent: Agent,
        forks: Forks,
        recorder: Option<Recorder>,
        worktree: Option<Worktree>,
        intent: Option<crate::tools::scheduling::WriteIntent>,
        browser_mode: BrowserMode,
        archive: Option<Arc<super::artifacts::Archive>>,
        orchestrator: bool,
        session_scope: Arc<super::sessions::Scope>,
    ) -> Arc<Self> {
        if let Some(rec) = &recorder {
            rec.set_browser_mode(Some(browser_mode.as_str().to_owned()));
            // Persist the first request prefix; later saves never replace it.
            rec.seed_setup(
                agent.system(),
                agent.tools().names().map(str::to_owned).collect(),
                agent
                    .client()
                    .effort_override()
                    .map(|e| e.as_str().to_string()),
            );
            if worktree.is_some() {
                rec.set_worktree(worktree.as_ref().map(Worktree::checkout));
            }
            // Titled from the start, for the saves made while a turn runs.
            if rec.meta().title.is_empty() {
                rec.set_title(&title);
            }
            agent.set_autosave(Some(rec.autosave()));
            agent.hooks().set_session(&rec.meta().id, rec.file());
            agent
                .file_history()
                .set_dir(crate::session::checkpoint::session_dir(&rec.meta().id));
        }
        // Name this conversation, task and agent on every runtime call and
        // resource claim, for waits that cross conversations.
        let session_id = recorder.as_ref().map(|rec| rec.meta().id.clone());
        let agent_name = def.as_ref().map_or("main", |d| d.name.as_str()).to_owned();
        let agent_type = def.as_ref().map(|d| d.name.clone());
        agent.runtime().set_identity(Identity {
            session: session_id,
            task: Some(id),
            agent: Some(agent_name),
            agent_type,
        });
        let created = unix_now();
        let (context_used, context_window) = (agent.context_tokens(), agent.context_window());
        let meta = Meta {
            status: Status::Idle,
            interrupted: false,
            compacting: false,
            model: agent.model().to_string(),
            effort: agent
                .client()
                .effort_override()
                .map(|e| e.as_str().to_string()),
            subagent_model: agent.client().subagent_model().map(str::to_string),
            context_used,
            context_window,
            turns: 0,
            started: None,
            elapsed: 0,
            handle: None,
            active_browser: BrowserMode::Auto,
            notify: true,
        };
        Arc::new_cyclic(|task: &Weak<Task>| {
            session_scope.set(task.clone());
            let events = task.clone();
            agent
                .subagents()
                .set_reporter(Arc::new(move |event: &Value| {
                    if let Some(task) = events.upgrade() {
                        // Publish terminal transitions even if a fast child
                        // finished before the first list refresh. Its full
                        // report belongs only to the parent's inbox.
                        let mut status = event.clone();
                        if let Some(fields) = status.as_object_mut() {
                            fields.remove("report");
                        }
                        task.push(status);
                    }
                }));
            // Runtime state changes reach the task stream immediately: call
            // phases, resource waits and holders no longer wait for a poll.
            let runtime_events = task.clone();
            agent.runtime().on_change(move || {
                if let Some(task) = runtime_events.upgrade() {
                    task.push_runtime();
                }
            });
            let permissions = agent.permissions().clone();
            permissions.set_asker(Some(Arc::new(WebAsker(task.clone()))));
            let wake = task.clone();
            agent.inbox().on_wake(move || {
                if let Some(task) = wake.upgrade() {
                    task.wake();
                }
            });
            Self {
                id,
                title: Mutex::new(title),
                def,
                files,
                created,
                usage: agent.usage().clone(),
                subagents: agent.subagents().clone(),
                shells: agent.shells().clone(),
                runtime: agent.runtime().clone(),
                inbox: agent.inbox().clone(),
                publishing: Mutex::default(),
                forks,
                browser_mode: Mutex::new(browser_mode),
                hooks: agent.hooks().clone(),
                history: agent.file_history().clone(),
                agent: tokio::sync::Mutex::new(agent),
                meta: Mutex::new(meta),
                log: Mutex::new(EventLog::default()),
                trajectory: Mutex::new(TrajectoryBuffer::default()),
                tx: broadcast::channel(MAX_LOG_EVENTS).0,
                permissions,
                questions: Mutex::new(std::collections::BTreeMap::new()),
                user_questions: Mutex::new(std::collections::BTreeMap::new()),
                next_question: std::sync::atomic::AtomicU64::new(1),
                recorder: Mutex::new(recorder),
                archive,
                worktree,
                _intent: intent,
                session_scope,
                orchestrator,
                parent: Mutex::new(None),
                unloaded: AtomicBool::new(false),
                snapshot_failed: AtomicBool::new(false),
                last_reply: Mutex::new(String::new()),
                last_runtime: Mutex::default(),
                last_wait: Mutex::default(),
                last_activity: Mutex::default(),
            }
        })
    }

    /// Makes `parent` the session this one reports finished turns to.
    pub fn set_parent(&self, parent: Weak<Task>) {
        let id = parent.upgrade().and_then(|task| task.session_id());
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_parent_session(id);
        }
        *self.parent.lock().unwrap() = Some(parent);
    }

    /// The session that created this one, if it is still alive.
    pub fn parent(&self) -> Option<Arc<Task>> {
        self.parent.lock().unwrap().as_ref().and_then(Weak::upgrade)
    }

    /// The inbox completion key for this session's finished turn, matching
    /// the key `notify_parent` reports under.
    pub(super) fn completion_key(&self) -> String {
        format!("session:{}", self.session_id().unwrap_or_default())
    }

    /// Marks a collected completion report as read, so it does not wake this
    /// task again.
    pub(super) fn acknowledge_completion(&self, key: &str) {
        self.inbox.acknowledge(key);
    }

    /// Saves what goes into the inbox. The agent drains that, and its
    /// receipts are committed in the same transaction as the transcript
    /// that then contains the input.
    fn save_input(&self, content: &[Value]) -> Option<i64> {
        let recorder = self.recorder.lock().unwrap();
        let rec = recorder.as_ref()?;
        rec.store()
            .enqueue_input(&rec.meta().id, content)
            .unwrap_or_else(|e| {
                self.push(
                    json!({"type":"hook", "message":format!("pending input was not saved: {e:#}")}),
                );
                None
            })
    }

    /// Queues a message for the running turn. `event` shows it in the
    /// conversation, once the model reads it.
    fn queue_message(&self, content: Vec<Value>, event: Value, mode: Delivery) {
        let receipt = self.save_input(&content);
        let _publish = self.publishing.lock().unwrap();
        self.inbox.send_visible(content, receipt, mode, event);
        self.push(json!({"type": "queue", "waiting": self.inbox.queued().len()}));
    }

    fn show_delivered(&self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        let _publish = self.publishing.lock().unwrap();
        for event in self.inbox.take_display(ids) {
            self.push(event);
        }
        self.push(json!({"type": "queue", "waiting": self.inbox.queued().len()}));
    }

    pub(super) fn withdraw(&self, id: u64) -> anyhow::Result<Option<Value>> {
        let recorder = self
            .recorder
            .lock()
            .unwrap()
            .as_ref()
            .map(|rec| (rec.store().clone(), rec.meta().id));
        let _publish = self.publishing.lock().unwrap();
        let event = self.inbox.withdraw_visible(id, |receipt| {
            if let Some((store, session)) = &recorder {
                store.withdraw_input(session, receipt)?;
            }
            Ok(())
        })?;
        if event.is_some() {
            self.push(json!({"type": "queue", "waiting": self.inbox.queued().len()}));
        }
        Ok(event)
    }

    fn mark_in_progress(&self, running: bool) {
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_interrupted(running);
        }
    }

    /// The saved parent session, if this task was created by `session_create`.
    pub fn parent_session_id(&self) -> Option<String> {
        self.recorder
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|rec| rec.meta().parent_session_id)
    }

    /// Tells the session that created this one that a turn finished, with its
    /// latest reply, the way a background subagent reports to its parent.
    fn notify_parent(&self, status: &str, report: &str) {
        let id = self.session_id().unwrap_or_default();
        let project = self.project_id();
        let parent = self.parent();
        let parent_session = self.parent_session_id();
        let store = self
            .recorder
            .lock()
            .unwrap()
            .as_ref()
            .map(|rec| rec.store().clone());
        let headers = store
            .as_ref()
            .and_then(|store| store.list_all().ok())
            .unwrap_or_default();
        let report = crate::tools::truncate(report.trim(), 8000);
        let text = format!(
            "<session-notification>\n<session_id>{id}</session_id>\n<title>{}</title>\n<status>{status}</status>\n<report>\n{report}\n</report>\n</session-notification>\nThe user has not seen this report; relay what matters. Use session_read to read more or session_send to follow up.",
            self.title(),
        );
        let blocks = vec![json!({"type":"text","text":text})];
        let live = parent.filter(|parent| {
            parent.project_id() == project
                && parent.session_id().is_none_or(|parent_id| {
                    headers
                        .iter()
                        .find(|meta| meta.id == parent_id)
                        .is_none_or(|meta| !meta.archived)
                })
        });
        if let Some(parent) = live {
            let receipt = parent.save_input(&blocks);
            parent
                .inbox
                .push_saved_report(self.completion_key(), blocks, receipt);
            return;
        }
        let Some(parent_id) = parent_session else {
            return;
        };
        let Some(store) = store else { return };
        let Some(meta) = headers.iter().find(|meta| meta.id == parent_id) else {
            return;
        };
        if meta.project_id != project {
            return;
        }
        // The same completion can be retried by a race with cancellation;
        // keep one unconsumed notification in the parent's saved inbox.
        if store
            .pending_inputs(&parent_id)
            .is_ok_and(|pending| pending.iter().any(|(_, content)| content == &blocks))
        {
            return;
        }
        if let Err(e) = store.enqueue_input(&parent_id, &blocks) {
            self.push(json!({
                "type": "hook",
                "message": format!("pending input was not saved: {e:#}")
            }));
        }
    }

    /// The task's current title.
    pub fn title(&self) -> String {
        self.title.lock().unwrap().clone()
    }

    /// Tells the desktop parent that this session needs the user's attention.
    /// Child sessions report to their creator, so only sessions the user
    /// started (or that wait on a permission/question) notify directly.
    fn notify_desktop(&self, kind: &str, body: &str, turn: usize, question: Option<u64>) {
        let Some(session_id) = self.session_id() else {
            return;
        };
        if matches!(kind, "completed" | "error") && self.parent.lock().unwrap().is_some() {
            return;
        }
        super::notify_desktop(super::desktop_notification(
            kind,
            &session_id,
            &self.title(),
            self.id,
            turn,
            question,
            body,
        ));
    }

    /// Renames the task and its saved session header, so a later autosave
    /// writes the new title too.
    pub fn set_title(&self, title: &str) {
        let title = title.trim().to_string();
        // Drop the title guard before taking the recorder lock, which
        // `save` holds while it reads the title.
        *self.title.lock().unwrap() = title.clone();
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_title_text(&title);
        }
    }

    /// Reloads a finished conversation that was unloaded to free memory.
    pub fn ensure_loaded(&self, agent: &mut Agent) {
        if !self.unloaded.load(Ordering::Acquire) {
            return;
        }
        let store = self
            .recorder
            .lock()
            .unwrap()
            .as_ref()
            .map(|rec| (rec.store().clone(), rec.meta().id));
        if let Some((store, id)) = store
            && let Ok((_, messages)) = store.load(&id)
        {
            agent.reload(messages);
            self.unloaded.store(false, Ordering::Release);
        }
    }

    /// The first user text the task was given, for naming it. A turn holding
    /// the agent leaves it empty; callers can fall back to the saved session.
    pub fn first_user_text(&self) -> Option<String> {
        if let Ok(mut agent) = self.agent.try_lock() {
            self.ensure_loaded(&mut agent);
            let messages = agent.conversation();
            if let Some(text) = messages
                .iter()
                .filter(|m| {
                    m.role == "user" && !m.content.iter().any(|b| b["type"] == "tool_result")
                })
                .find_map(|m| user_text(&m.content))
            {
                return Some(text);
            }
        }
        // While the first turn holds the agent, the prompt may not be in the
        // conversation yet; the task's own user event carries it.
        self.log.lock().unwrap().first_prompt.clone()
    }

    /// The task's status as the API reports it.
    pub fn status_str(&self) -> &'static str {
        self.meta.lock().unwrap().status.as_str()
    }

    pub(super) fn pending_questions(&self) -> Vec<Value> {
        self.user_questions
            .lock()
            .unwrap()
            .iter()
            .map(|(id, q)| json!({"id": id, "request": q.request}))
            .collect()
    }

    /// The latest assistant reply's text, for another session reading this
    /// one's result.
    pub fn last_text(&self) -> String {
        if self.unloaded.load(Ordering::Acquire) {
            return self.last_reply.lock().unwrap().clone();
        }
        let Ok(agent) = self.agent.try_lock() else {
            return self.last_reply.lock().unwrap().clone();
        };
        let since = agent.conversation_len().saturating_sub(6);
        agent.last_text(since)
    }

    /// The saved session the task records to.
    pub fn session_id(&self) -> Option<String> {
        self.recorder
            .lock()
            .unwrap()
            .as_ref()
            .map(|rec| rec.meta().id.clone())
    }

    /// The project the saved conversation belongs to, if any.
    pub fn project_id(&self) -> Option<String> {
        self.recorder
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|rec| rec.meta().project_id)
    }

    pub fn set_project_id(&self, id: Option<String>) {
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_project_id(id);
        }
    }

    pub fn set_browser_mode(&self, mode: BrowserMode) {
        *self.browser_mode.lock().unwrap() = mode;
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_browser_mode(Some(mode.as_str().to_owned()));
        }
        self.push(json!({"type": "browser_mode", "mode": mode.as_str()}));
    }

    /// Saves the conversation, and its checkpoints, as they are now.
    fn save(&self, agent: &Agent) {
        self.save_snapshot(agent, false);
    }

    fn save_snapshot(&self, agent: &Agent, failed: bool) {
        let mut recorder = self.recorder.lock().unwrap();
        let Some(rec) = recorder.as_mut() else { return };
        if rec.meta().title.is_empty() {
            rec.set_title(&self.title());
        }
        rec.autosave().received(self.inbox.take_receipts());
        let messages = agent.conversation();
        // A failed first request rolls back the unsent turn. An ordinary empty
        // save means rewind and would cascade-delete its diagnostic events.
        let keep_failed = failed && messages.is_empty() && rec.autosave().supports_incremental();
        let saved = if keep_failed {
            rec.save_failed_empty(agent.model())
        } else {
            rec.save(&messages, agent.model())
        };
        self.snapshot_failed
            .store(saved.is_err(), Ordering::Release);
        if let Err(e) = saved
            .and_then(|()| {
                if messages.is_empty() && !keep_failed {
                    // A rewind to the beginning deleted the owning session
                    // and its events. Don't reattach the pending tail later.
                    self.trajectory.lock().unwrap().events.clear();
                    return Ok(());
                }
                self.subagents.sync();
                self.flush_trajectory(rec)
            })
            .and_then(|()| agent.file_history().save())
        {
            drop(recorder);
            self.push(json!({"type": "hook", "message": format!("the conversation was not saved: {e:#}")}));
        }
    }

    /// Appends pending trajectory events through an already-held recorder.
    /// Nothing is written when no events are pending.
    fn flush_trajectory(&self, rec: &Recorder) -> anyhow::Result<()> {
        let frames = std::mem::take(&mut self.trajectory.lock().unwrap().events);
        if frames.is_empty() {
            return Ok(());
        }
        let result = frames
            .iter()
            .map(|data| serde_json::from_str(data))
            .collect::<Result<Vec<Value>, _>>()
            .map_err(anyhow::Error::from)
            .and_then(|events| rec.append_trajectory(&events));
        if let Err(error) = result {
            let mut pending = self.trajectory.lock().unwrap();
            let mut retry = frames;
            retry.append(&mut pending.events);
            pending.events = retry;
            return Err(error);
        }
        Ok(())
    }

    fn flush_incremental(&self) {
        let recorder = self.recorder.lock().unwrap();
        if let Some(rec) = recorder.as_ref()
            && rec.autosave().supports_incremental()
        {
            let _ = self.flush_trajectory(rec);
        }
    }

    /// Best-effort flush of pending trajectory events, e.g. when a turn ends
    /// after its last save. Failures leave the conversation save to report.
    fn persist_trajectory(&self) {
        let recorder = self.recorder.lock().unwrap();
        let Some(rec) = recorder.as_ref() else {
            // No saved session to attach a trajectory to.
            self.trajectory.lock().unwrap().events.clear();
            return;
        };
        let _ = self.flush_trajectory(rec);
    }

    /// Persists this task's worktree checkout and lease so a restart can
    /// find, verify and report it, and saves the checkout with the session.
    pub(super) fn persist_worktree(&self) -> Option<Value> {
        let tree = self.worktree.as_ref()?;
        let session = self.session_id().unwrap_or_default();
        let mut lease = tree.lease(
            &session,
            Some(&self.id.to_string()),
            &format!("web task {}", self.id),
            "active",
            None,
        );
        if session.is_empty() {
            return Some(lease);
        }
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_worktree(Some(tree.checkout()));
        }
        lease["session_id"] = json!(session);
        let _ = self.runtime.manager().save_worktree(&lease);
        Some(lease)
    }

    /// Settles the task's worktree when the task is deleted: removes it if
    /// nothing changed and no background process still runs there, otherwise
    /// keeps it. Returns the structured report (including any merge
    /// conflicts and the readable message); nothing is merged automatically.
    pub(super) fn settle_worktree(&self) -> Option<Value> {
        let tree = self.worktree.as_ref()?;
        let busy = self.shells.list().iter().any(|(_, _, running)| *running)
            || self
                .subagents
                .list()
                .iter()
                .any(|subagent| subagent["status"] == "running");
        let message = tree.settle(busy);
        let mut report = tree.report().unwrap_or_else(|| json!({}));
        report["message"] = json!(message);
        if tree.has_conflicts() {
            self.runtime.manager().worktree_merge_conflict();
        }
        let removed = report["removed"].as_bool().unwrap_or(false);
        let session = self.session_id().unwrap_or_default();
        let lease = tree.lease(
            &session,
            Some(&self.id.to_string()),
            &format!("web task {}", self.id),
            if removed { "removed" } else { "kept" },
            None,
        );
        let _ = self.runtime.manager().save_worktree(&lease);
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_worktree(Some(tree.checkout()));
        }
        self.push(json!({"type": "note", "text": message}));
        Some(report)
    }

    pub(super) fn review_root(&self) -> std::io::Result<std::path::PathBuf> {
        match &self.worktree {
            Some(tree) => Ok(tree.workdir.clone()),
            None => std::env::current_dir(),
        }
    }

    fn review_event(&self, checkpoint: &Checkpoint) -> Option<Value> {
        let root = self.review_root().ok()?;
        let mut files = Vec::new();
        for (path, before) in &checkpoint.files {
            let Some(name) = path.strip_prefix(&root).ok().and_then(|p| p.to_str()) else {
                continue;
            };
            if harness_workspace::files::validate(name).is_err() {
                continue;
            }
            let written = checkpoint.written.get(path);
            // Older sessions only saved preimages. Never compare them with today's file.
            if written.is_none() && !checkpoint.turn.is_empty() {
                continue;
            }
            let lines = written.and_then(|w| w.lines);
            files.push(json!({"path": name, "created": before.is_none(),
                "added": lines.map(|l| l.0), "removed": lines.map(|l| l.1)}));
        }
        if files.is_empty() {
            return None;
        }
        Some(json!({"type": "turn_changes", "turn": checkpoint.turn, "files": files}))
    }

    /// Each turn's reviewable changes, oldest first, for the changes tab's
    /// turn picker. Old sessions without a turn ID cannot be compared by turn
    /// and stay in the whole-task list instead.
    pub(super) fn review_turns(&self, root: &std::path::Path) -> Vec<Value> {
        let own = self.review_root().ok();
        let mut turns = Vec::new();
        for checkpoint in self.history.review_checkpoints() {
            if checkpoint.turn.is_empty() {
                continue;
            }
            let base = own.as_deref().unwrap_or(root);
            let mut files = Vec::new();
            for (path, before) in &checkpoint.files {
                let Some(name) = path
                    .strip_prefix(base)
                    .ok()
                    .or_else(|| path.strip_prefix(root).ok())
                    .and_then(|p| p.to_str())
                else {
                    continue;
                };
                if harness_workspace::files::validate(name).is_err() {
                    continue;
                }
                let Some(written) = checkpoint.written.get(path) else {
                    continue;
                };
                let lines = written.lines;
                files.push(json!({"path": name, "created": before.is_none(),
                    "added": lines.map(|l| l.0), "removed": lines.map(|l| l.1)}));
            }
            if files.is_empty() {
                continue;
            }
            turns.push(json!({
                "turn": checkpoint.turn,
                "prompt": checkpoint.prompt,
                "files": files,
            }));
        }
        turns
    }

    fn push_review(&self) {
        if let Some(checkpoint) = self.history.take_review()
            && let Some(event) = self.review_event(&checkpoint)
        {
            self.push(event);
        }
    }

    /// The reset and transcript events that show `agent`'s conversation now.
    fn replay_events(&self, agent: &Agent) -> Vec<Value> {
        let mut events = vec![json!({"type": "reset"})];
        // Place each review just before the next prompt, even when two
        // prompts have identical text or a turn contains several tool calls.
        let mut reviews = BTreeMap::new();
        let conversation = agent.conversation();
        let archived = conversation.len() - agent.messages().len();
        let mut end = conversation.len();
        for checkpoint in self.history.transcript_checkpoints(archived).iter().rev() {
            if let Some(event) = self.review_event(checkpoint) {
                reviews.insert(end, event);
            }
            end = checkpoint.message;
        }
        let artifacts = self
            .session_id()
            .zip(self.archive.as_ref())
            .and_then(|(session, archive)| archive.list_session(&session).ok())
            .unwrap_or_default();
        let history = history_events(&conversation, &reviews, &artifacts);
        let (interrupted, elapsed) = {
            let meta = self.meta.lock().unwrap();
            (meta.interrupted, meta.elapsed)
        };
        let mut observed = replay::Transcript::default();
        let read = {
            let recorder = self.recorder.lock().unwrap();
            let result = recorder
                .as_ref()
                .map(|rec| {
                    rec.store()
                        .visit_trajectory(&rec.meta().id, &mut |event| observed.push(event))
                })
                .transpose();
            for event in self.trajectory.lock().unwrap().snapshot() {
                observed.push(event);
            }
            result
        };
        match read {
            Ok(_) => events.extend(observed.merge(history, interrupted)),
            Err(e) => {
                events.extend(history);
                events.push(json!({"type":"hook","message":format!("无法读取执行记录，已恢复对话消息。{e:#}")}));
            }
        }
        // End any unfinished reasoning or calls without reviving a spinner
        // on the next user turn. This is a display event only.
        if !matches!(
            events.last().unwrap()["type"].as_str(),
            Some("done" | "error" | "cancelled")
        ) {
            events.push(json!({"type":"done", "pending_tasks":0, "elapsed_seconds":elapsed}));
        }
        events.push(context_event(
            agent.context_tokens(),
            agent.context_window(),
        ));
        events
    }

    /// Shows the conversation `agent` holds now from the start: a `reset`
    /// event, which clears what the UI shows, then its messages as events.
    pub fn replay(&self, agent: &Agent) {
        {
            let mut meta = self.meta.lock().unwrap();
            meta.context_used = agent.context_tokens();
            meta.context_window = agent.context_window();
        }
        let events = self.replay_events(agent);
        // A reset and its replacement are a single publication boundary.
        // A viewer can never subscribe halfway through a replay. Never
        // append synthetic replay frames to the durable trajectory.
        let mut log = self.log.lock().unwrap();
        for event in events {
            let _ = self.tx.send(log.push(&event));
        }
    }

    /// The prompts the conversation can go back to before, the most recent
    /// first.
    pub fn checkpoints(&self, agent: &Agent) -> Vec<Value> {
        agent
            .file_history()
            .checkpoints()
            .iter()
            .rev()
            .map(|c| {
                json!({
                    "message": c.message,
                    "prompt": c.prompt,
                    "time": c.time,
                    "files": c.files.len(),
                })
            })
            .collect()
    }

    /// Goes back to before the prompt at `message` (`agent` is the task's,
    /// locked): the files `edit` and `write` changed since, with `code`,
    /// and the conversation, with `conversation`, whose prompt comes back.
    pub fn rewind(
        &self,
        agent: &mut Agent,
        message: usize,
        code: bool,
        conversation: bool,
    ) -> anyhow::Result<Option<String>> {
        if !agent
            .file_history()
            .checkpoints()
            .iter()
            .any(|c| c.message == message)
        {
            anyhow::bail!("there is no prompt to go back to there");
        }
        if code {
            let changes = agent.file_history().changes(message)?;
            crate::session::checkpoint::restore(&changes)?;
            self.push(json!({"type": "hook", "message": format!("restored {} files as they were before that prompt", changes.len())}));
        }
        let prompt = if conversation {
            agent.rewind(message)
        } else {
            None
        };
        if let Some(prompt) = &prompt {
            // Record a boundary in the audit trail so replay never brings
            // back a discarded turn. Do not rewrite the original events.
            let turn = user_prompt_count(&agent.conversation());
            self.push(json!({"type":"rewind", "turn":turn, "prompt":prompt}));
            self.replay(agent);
        }
        self.save(agent);
        Ok(prompt)
    }

    /// Answers question `id` about a tool call; false if nothing waits
    /// for it.
    pub fn answer(&self, id: u64, answer: Answer) -> bool {
        let Some(tx) = self.questions.lock().unwrap().remove(&id) else {
            return false;
        };
        let name = match &answer {
            Answer::Allow => "allow",
            Answer::AllowAlways => "always",
            Answer::Deny(_) => "deny",
        };
        self.push(json!({"type": "permission_answered", "id": id, "answer": name}));
        tx.send(answer).is_ok()
    }

    pub fn answer_question(
        &self,
        id: u64,
        answer: crate::tools::question::Answer,
    ) -> Result<bool, &'static str> {
        let mut pending = self.user_questions.lock().unwrap();
        let Some(question) = pending.get(&id) else {
            return Ok(false);
        };
        question.request.validate_answer(&answer)?;
        let (status, shown) = match &answer {
            crate::tools::question::Answer::Selected { index } => (
                "selected",
                Some(question.request.options[*index].label.clone()),
            ),
            crate::tools::question::Answer::Custom { text } => ("custom", Some(text.clone())),
            crate::tools::question::Answer::Cancelled {} => ("cancelled", None),
        };
        let question = pending.remove(&id).unwrap();
        drop(pending);
        self.push(
            json!({"type": "user_question_answered", "id": id, "status": status, "answer": shown}),
        );
        Ok(question.answer.send(answer).is_ok())
    }

    fn pending_background(&self) -> usize {
        self.subagents.running_in_background() + self.runtime.pending()
    }

    // An error can end the parent turn while its detached work is still running.
    pub(super) fn needs_power(&self) -> bool {
        self.is_active() || self.pending_background() > 0
    }

    /// Whether a turn runs or background work waits for it, as the desktop's
    /// 任务 list shows: deleting the task would stop that work.
    pub fn is_active(&self) -> bool {
        matches!(
            self.meta.lock().unwrap().status,
            Status::Running | Status::Waiting
        )
    }

    pub fn summary(&self) -> Value {
        // Event producers that update status and append an event take `meta`
        // before `log`. Read them in the same order so a finished status and
        // its final event sequence stay in one consistent snapshot.
        let meta = self.meta.lock().unwrap();
        let event_seq = self.log.lock().unwrap().next_seq();
        // The pending maps are the source of truth. A task may still have
        // other calls running while one request waits for the user, so its
        // overall status does not necessarily change to `waiting`. RAII
        // guards in WebAsker remove entries after answers or cancellation.
        let pending_permission_ids: Vec<u64> =
            self.questions.lock().unwrap().keys().copied().collect();
        let pending_question_ids: Vec<u64> = self
            .user_questions
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        let queued = self.inbox.queued();
        let pending_permissions = pending_permission_ids.len();
        let pending_questions = pending_question_ids.len();
        json!({
            "id": self.id,
            "title": self.title(),
            "agent": self.def.as_ref().map_or("main", |d| d.name.as_str()),
            "model": meta.model,
            "browser_mode": *self.browser_mode.lock().unwrap(),
            "effort": meta.effort,
            "subagent_model": meta.subagent_model,
            "status": meta.status.as_str(),
            // The current event count lets notification streams begin after
            // history instead of announcing events that have already happened.
            "event_seq": event_seq,
            "pending_permissions": pending_permissions,
            "pending_questions": pending_questions,
            "pending_permission_ids": pending_permission_ids,
            "pending_question_ids": pending_question_ids,
            "queued": queued,
            "runtime": self.runtime_snapshot(),
            "wait": self.runtime.wait(),
            "turns": meta.turns,
            "created": self.created,
            "started": meta.started.unwrap_or(0),
            "elapsed": meta.elapsed,
            "active": meta.handle.is_some(),
            "pending_tasks": self.pending_background(),
            "permission_mode": self.permissions.mode().as_str(),
            "session_id": self.session_id(),
            "project_id": self.project_id(),
            "orchestrator": self.orchestrator,
            "interrupted": meta.interrupted,
            "compacting": meta.compacting,
            "worktree": self.worktree.as_ref().map(Worktree::summary),
            "context": context_json(meta.context_used, meta.context_window),
            "usage": usage_json(&self.usage),
        })
    }

    pub(super) fn trajectory_meta(&self) -> Option<session::Meta> {
        self.recorder.lock().unwrap().as_ref().map(Recorder::meta)
    }

    /// The task's trajectory so far: saved events followed by events still
    /// buffered for the next flush. Taken under the recorder lock and then
    /// the buffer lock, the same order a flush uses, so a concurrent save
    /// neither drops nor duplicates events.
    pub fn trajectory_events(&self) -> anyhow::Result<Vec<Value>> {
        let recorder = self.recorder.lock().unwrap();
        let mut events = match recorder.as_ref() {
            Some(rec) => rec.trajectory()?,
            None => Vec::new(),
        };
        events.extend(self.trajectory.lock().unwrap().snapshot());
        Ok(events)
    }

    /// The task's current model resolved on `client`'s providers, or
    /// `client` itself if that model no longer resolves.
    pub fn current_client(&self, client: &Client) -> Client {
        let model = self.meta.lock().unwrap().model.clone();
        client
            .switch_resolved(&model)
            .unwrap_or_else(|_| client.clone())
    }

    /// Moves `agent` (this task's, locked) to `client`.
    pub fn set_client(&self, agent: &mut Agent, client: Client) {
        let model = client.spec().to_string();
        let effort = client.effort_override().map(|e| e.as_str().to_string());
        let subagent_model = client.subagent_model().map(str::to_string);
        agent.set_client(client);
        self.push(json!({"type": "model", "model": model}));
        {
            let mut meta = self.meta.lock().unwrap();
            meta.model = model;
            meta.effort = effort;
            meta.subagent_model = subagent_model;
        }
        self.push_context(agent);
    }

    /// Overrides the task's effort, or restores the configured one with
    /// `None`, as the CLI's `/effort` does. Kept across model switches.
    pub fn set_effort(&self, agent: &mut Agent, effort: Option<Effort>) {
        let mut client = agent.client().clone();
        client.set_effort(effort);
        let shown = effort.map(|e| e.as_str().to_string());
        let resolved = client.effort().as_str().to_string();
        agent.set_client(client);
        self.meta.lock().unwrap().effort = shown.clone();
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_effort(shown.clone());
        }
        self.push(json!({"type": "effort", "effort": shown, "resolved": resolved}));
    }

    /// Chooses the subagent model for this task, or follows the main model
    /// with `None`, as the CLI's `/model` subagent tab does.
    pub fn set_subagent_model(&self, agent: &mut Agent, model: Option<&str>) -> Result<(), String> {
        let mut client = agent.client().clone();
        client
            .set_subagent_model(model)
            .map_err(|e| format!("{e:#}"))?;
        let resolved = client.subagent_model().map(str::to_string);
        agent.set_client(client);
        self.meta.lock().unwrap().subagent_model = resolved.clone();
        self.push(json!({"type": "subagent_model", "model": resolved}));
        Ok(())
    }

    /// Records and broadcasts how full `agent`'s context window is.
    fn push_context(&self, agent: &Agent) {
        if self.unloaded.load(Ordering::Acquire) {
            return;
        }
        self.set_context(agent.context_tokens(), agent.context_window());
    }

    fn set_context(&self, used: u64, window: u64) {
        {
            let mut meta = self.meta.lock().unwrap();
            meta.context_used = used;
            meta.context_window = window;
        }
        self.push(context_event(used, window));
    }

    /// Assign the sequence number, queue for persistence and broadcast under
    /// one lock. Concurrent producers cannot reorder the on-disk trajectory.
    pub fn push(&self, value: Value) {
        let mut log = self.log.lock().unwrap();
        let event = log.push(&value);
        self.trajectory
            .lock()
            .unwrap()
            .events
            .push_back(event.data.clone());
        let _ = self.tx.send(event);
    }

    /// Broadcast a live-only event (runtime state) without adding it to the
    /// durable trajectory.
    fn push_live(&self, value: Value) {
        // Keep this outside the transcript sequence space. A snapshot
        // must neither consume a durable cursor nor replay stale activity.
        let _ = self.tx.send(Sequenced {
            seq: 0,
            live: true,
            data: value.to_string().into(),
            thinking: false,
        });
    }

    fn follow(&self, from: usize) -> (log::Backlog, broadcast::Receiver<Sequenced>) {
        let log = self.log.lock().unwrap();
        (log.backlog(from), self.tx.subscribe())
    }

    /// Slow receivers catch up from their own cursor, including when they
    /// lag while reading a large backlog. Never hold a task alive just for SSE.
    pub fn subscribe(
        self: &Arc<Self>,
        from: usize,
    ) -> impl futures::Stream<Item = std::io::Result<Sequenced>> + use<> {
        let state = (Arc::downgrade(self), self.follow(from), from);
        futures::stream::try_unfold(
            state,
            |(task, (mut backlog, mut rx), mut cursor)| async move {
                loop {
                    let event = if let Some(event) = backlog.next().await? {
                        event
                    } else {
                        match rx.recv().await {
                            Ok(event) => event,
                            Err(broadcast::error::RecvError::Closed) => return Ok(None),
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let Some(live) = task.upgrade() else {
                                    return Ok(None);
                                };
                                (backlog, rx) = live.follow(cursor);
                                continue;
                            }
                        }
                    };
                    if !event.live {
                        cursor = event.seq + 1;
                    }
                    return Ok(Some((event, (task, (backlog, rx), cursor))));
                }
            },
        )
    }

    /// The zero-based prompt index for the next user prompt. The agent's
    /// conversation is authoritative; if a short background action holds
    /// the lock, the highest numbered user event already logged gives the
    /// same answer.
    fn next_prompt_turn(&self) -> usize {
        if let Ok(mut agent) = self.agent.try_lock() {
            self.ensure_loaded(&mut agent);
            return user_prompt_count(&agent.conversation());
        }
        self.log.lock().unwrap().next_prompt
    }

    /// This conversation's runtime snapshot plus the live runtimes of its
    /// subagents, so their calls, waits and resources reach parent events.
    pub(super) fn runtime_snapshot(&self) -> Value {
        let mut snapshot = self.runtime.snapshot();
        if let Some(object) = snapshot.as_object_mut() {
            object.insert(
                "agents".to_owned(),
                Value::Array(self.subagents.runtime_snapshots()),
            );
        }
        snapshot
    }

    fn status_event(&self, meta: &Meta, runtime: Value, wait: Option<Value>) -> Value {
        json!({
            "type": "status",
            "status": meta.status.as_str(),
            "model": meta.model,
            "active": meta.handle.is_some(),
            "started": meta.started.unwrap_or(0),
            "elapsed": meta.elapsed,
            "wait": wait,
            "runtime": runtime,
        })
    }

    fn push_status(&self, meta: &Meta) {
        super::TASK_STATUS_CHANGED.notify_one();
        let runtime = self.runtime_snapshot();
        let wait = self.runtime.wait();
        // Keep runtime-event deduplication in step with the status snapshot.
        *self.last_runtime.lock().unwrap() = runtime_signature(&runtime);
        *self.last_wait.lock().unwrap() = wait.as_ref().map(Value::to_string).unwrap_or_default();
        *self.last_activity.lock().unwrap() = runtime_activity(&runtime);
        self.push(self.status_event(meta, runtime, wait));
    }

    /// Pushes a runtime snapshot whenever live calls, waits, resources or
    /// background processes change. When the wait reason or holder changes,
    /// also pushes a status event so existing clients refresh immediately
    /// instead of waiting for their periodic task poll.
    fn push_runtime(&self) {
        let runtime = self.runtime_snapshot();
        let wait = self.runtime.wait();
        let signature = runtime_signature(&runtime);
        {
            let mut last = self.last_runtime.lock().unwrap();
            if *last == signature {
                return;
            }
            *last = signature;
        }
        let wait_key = wait.as_ref().map(Value::to_string).unwrap_or_default();
        let wait_changed = {
            let mut last = self.last_wait.lock().unwrap();
            let changed = *last != wait_key;
            *last = wait_key;
            changed
        };
        let activity = runtime_activity(&runtime);
        let activity_changed = {
            let mut last = self.last_activity.lock().unwrap();
            let changed = *last != activity;
            *last = activity;
            changed
        };
        let status = (wait_changed || activity_changed).then(|| {
            let meta = self.meta.lock().unwrap();
            self.status_event(&meta, runtime.clone(), wait.clone())
        });
        self.push_live(json!({"type": "runtime", "runtime": runtime, "wait": wait}));
        if let Some(event) = status {
            self.push_live(event);
        }
    }

    /// Steering a running turn must wake a wait rather than start a second
    /// model request concurrently. Other work keeps its normal busy check.
    pub fn send(self: &Arc<Self>, work: Work, user: Value) -> Result<(), &'static str> {
        self.send_with_delivery(work, user, Delivery::Steer)
    }

    pub(super) async fn stop_process(&self, id: &str) -> Result<bool, String> {
        // A user-stopped background task always wants the model's attention:
        // a running turn reads the note at its next step, and an idle or
        // waiting task starts a turn instead of leaving it for a later prompt.
        let stopped = if id.starts_with("mcp_") {
            self.runtime.mcp_tasks().stop_for_user(id, true).await?
        } else {
            self.shells.stop_and_wait(id, true).await?
        };
        self.push_runtime();
        Ok(stopped)
    }

    pub(super) fn send_with_delivery(
        self: &Arc<Self>,
        work: Work,
        user: Value,
        mode: Delivery,
    ) -> Result<(), &'static str> {
        let meta = self.meta.lock().unwrap();
        if meta.handle.is_some() {
            if user["text"].as_str().is_some_and(crate::prompt::is_init) {
                return Err("请在当前回合结束后运行 /init。");
            }
            // Steering can choose among tools already offered, but it must
            // never expand a running turn's access to a personal profile.
            let target = work.browser();
            if target != BrowserMode::Auto
                && target != meta.active_browser
                && (meta.active_browser != BrowserMode::Auto
                    || (target == BrowserMode::Chrome && !crate::chrome::enabled()))
            {
                return Err(
                    "The requested browser is unavailable during this turn. Send the request after it finishes.",
                );
            }
            if let Work::Turn(content) | Work::Browser(content, _) = work {
                self.queue_message(content, user, mode);
                return Ok(());
            }
        }
        self.start_locked(work, user, meta)
    }

    /// Starts `work` in the background, like [`Task::start_turn`].
    pub fn start(self: &Arc<Self>, work: Work, user: Value) -> Result<(), &'static str> {
        self.start_locked(work, user, self.meta.lock().unwrap())
    }

    /// Starting under the caller's state lock keeps automatic wakeups and
    /// explicit cancellation ordered with the handle they observe.
    fn start_locked(
        self: &Arc<Self>,
        work: Work,
        user: Value,
        mut meta: std::sync::MutexGuard<'_, Meta>,
    ) -> Result<(), &'static str> {
        if meta.handle.is_some() {
            return Err("the task is still running; wait for it or cancel it");
        }
        meta.status = Status::Running;
        meta.compacting = false;
        if meta.interrupted {
            // On later restarts the interruption flag will be gone. Keep
            // the boundary so old pending calls cannot claim new results.
            self.push(json!({"type":"resumed"}));
            let recoveries: Vec<_> = self.runtime.manager().snapshot().tasks.into_iter()
                .filter(|task| task.recovery.is_some() && task.recovery.as_deref() != Some("acknowledged"))
                .rev().take(16).map(|task| json!({
                    "id":task.id(), "tool":task.descriptor.tool, "handle":task.handle, "state":task.state, "recovery":task.recovery
                })).collect();
            if !recoveries.is_empty() {
                self.inbox.push(format!("<runtime-recovery>Check these results before acting. A local adoptable process is still active. The user can attach it from the runtime menu. Remote work may still be running. Avoid repeating side effects. {}</runtime-recovery>", json!(recoveries)), false);
            }
        }
        meta.interrupted = false;
        self.mark_in_progress(true);
        meta.active_browser = work.browser();
        meta.notify = !matches!(&work, Work::Compact(_));
        meta.turns += 1;
        if meta.started.is_none() {
            meta.started = Some(unix_now());
            meta.elapsed = 0;
        }
        // An explicit prompt can replace a waiting turn before a wakeup
        // finishes it. Emit its review before the new user message.
        if user["type"] == "user" {
            self.push_review();
        }
        // A `/command` as typed, for the checkpoints and hooks.
        let command = user["text"]
            .as_str()
            .filter(|t| t.starts_with('/'))
            .map(String::from);
        // User prompts carry their zero-based boundary index so the UI can
        // offer a fork after each finished reply. Compaction commands and wake
        // notices are not prompt boundaries.
        let mut user = user;
        if user["type"] == "user" && !matches!(work, Work::Compact(_)) {
            user["turn"] = json!(self.next_prompt_turn());
        }
        self.push(user);
        self.push_status(&meta);

        let task = self.clone();
        let run = async move {
            let mut agent = task.agent.lock().await;
            task.ensure_loaded(&mut agent);
            let observer = &mut WebObserver::new(&task);
            let turn = Box::pin(async {
                match work {
                    Work::Turn(content) => {
                        if let Some(command) = &command {
                            agent.set_prompt_label(command);
                        }
                        agent.run_turn(content, observer).await
                    }
                    Work::Browser(content, tools) => {
                        if let Some(command) = &command {
                            agent.set_prompt_label(command);
                        }
                        agent.run_turn_with_tools(*tools, content, observer).await
                    }
                    Work::Compact(focus) => agent.compact(focus.as_deref(), observer).await,
                    Work::Skill(skill, args, content) => {
                        if let Some(command) = &command {
                            agent.set_prompt_label(command);
                        }
                        agent.queue_skill(skill, args, task.forks.clone());
                        agent.run_turn(content, observer).await
                    }
                }
            });
            let result = {
                let run = async {
                    if let Some(tree) = task.worktree.as_ref() {
                        crate::subagent::worktree::scope(tree, turn).await
                    } else {
                        turn.await
                    }
                };
                // A panic must still finish the task with a terminal error
                // event instead of leaving its status running forever.
                let run = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(run));
                tokio::pin!(run);
                // A slow provider or an approval can keep the current round
                // open indefinitely. Save streamed text and in-flight calls
                // even when no round boundary is reached.
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                tick.tick().await;
                loop {
                    tokio::select! {
                        result = &mut run => break match result {
                            Ok(result) => result,
                            Err(payload) => {
                                let message = payload
                                    .downcast_ref::<&str>()
                                    .map(|s| (*s).to_owned())
                                    .or_else(|| payload.downcast_ref::<String>().cloned())
                                    .unwrap_or_else(|| "unknown panic".to_owned());
                                Err(anyhow::anyhow!("the turn stopped unexpectedly: {message}"))
                            }
                        },
                        _ = tick.tick() => {
                            task.flush_incremental();
                            task.push_runtime();
                        }
                    }
                }
            };
            agent.finish_cancelled().await;
            task.push_context(&agent);
            task.finish(result, &mut agent);
            drop(agent);
            // Reports that arrived as the turn ended get a turn of their own.
            task.wake();
        };
        // Holding `meta` until the handle is stored keeps `finish` (which
        // takes the same lock) from running first.
        let actor = harness_core::tools::documents::ActorContext {
            task: Some(self.id),
            turn: Some(format!("turn-{}", meta.turns)),
        };
        let run = harness_core::tools::documents::actor_scope(actor, run);
        let run = super::browser::LEASE.scope(Default::default(), run);
        let run =
            super::artifacts::RUN.scope((Arc::downgrade(self), crate::util::random_token()), run);
        meta.handle = Some(tokio::spawn(run).abort_handle());
        Ok(())
    }

    /// Starts a turn for what waits in the agent's inbox, such as a
    /// background subagent's report, unless a turn is running: that one
    /// takes it along.
    fn wake(self: &Arc<Self>) {
        let meta = self.meta.lock().unwrap();
        if matches!(meta.status, Status::Idle | Status::Waiting)
            && meta.handle.is_none()
            && self.inbox.wants_turn()
        {
            let _ = self.start_locked(Work::Turn(Vec::new()), json!({"type": "wake"}), meta);
        }
    }

    fn finish(self: &Arc<Self>, result: anyhow::Result<()>, agent: &mut Agent) {
        let report = {
            let since = agent.conversation_len().saturating_sub(6);
            agent.last_text(since)
        };
        let mut meta = self.meta.lock().unwrap();
        // Cancellation can win after the last await but before this state
        // lock. Its explicit save owns the interrupted conversation.
        if meta.status == Status::Cancelled {
            return;
        }
        meta.handle = None;
        meta.compacting = false;
        if self.hooks.has(Event::Notification) {
            let (task, turns) = (Arc::downgrade(self), meta.turns);
            tokio::spawn(async move {
                tokio::time::sleep(IDLE_NOTICE).await;
                let Some(task) = task.upgrade() else { return };
                let (idle, model) = {
                    let meta = task.meta.lock().unwrap();
                    (
                        meta.turns == turns && meta.status == Status::Idle,
                        meta.model.clone(),
                    )
                };
                if idle {
                    let message =
                        format!("The task \"{}\" is waiting for your input", task.title());
                    task.hooks
                        .notification("idle_prompt", &message, &model)
                        .await;
                }
            });
        }
        let elapsed = meta
            .started
            .map(|started| unix_now().saturating_sub(started))
            .unwrap_or(0);
        let mut notice: Option<(&'static str, String)> = None;
        match result {
            Ok(()) => {
                super::browser::complete();
                let pending = self.pending_background();
                let waiting = pending > 0 || self.inbox.wants_turn();
                meta.status = if waiting {
                    Status::Waiting
                } else {
                    Status::Idle
                };
                self.mark_in_progress(waiting);
                if waiting {
                    self.save(agent);
                    self.push(json!({"type": "waiting", "pending_tasks": pending}));
                } else {
                    meta.started = None;
                    meta.elapsed = elapsed;
                    self.record_elapsed(elapsed);
                    self.save(agent);
                    self.push_review();
                    self.push(json!({"type": "done", "pending_tasks": pending, "elapsed_seconds": elapsed}));
                    notice = Some(("completed", report.clone()));
                }
            }
            Err(e) => {
                meta.status = Status::Error;
                self.mark_in_progress(false);
                self.show_delivered(&agent.preserve_pending_input());
                meta.context_used = agent.context_tokens();
                meta.context_window = agent.context_window();
                self.push(context_event(meta.context_used, meta.context_window));
                meta.started = None;
                meta.elapsed = elapsed;
                self.record_elapsed(elapsed);
                self.save_snapshot(agent, true);
                self.push_review();
                let message = format!("{e:#}");
                self.push(json!({"type": "error", "message": message.clone(), "elapsed_seconds": elapsed}));
                notice = Some(("error", message));
            }
        }
        if !meta.notify {
            notice = None;
        }
        let turns = meta.turns;
        let finished = match meta.status {
            Status::Idle => Some("completed"),
            Status::Error => Some("error"),
            _ => None,
        };
        self.push_status(&meta);
        drop(meta);
        if let Some((kind, body)) = notice {
            self.notify_desktop(kind, &body, turns, None);
        }
        if let Some(status) = finished {
            self.notify_parent(status, &report);
            if !self.inbox.wants_turn() {
                self.release_finished(agent);
            }
        }
    }

    /// A finished task keeps only a shorter replay tail and drops its
    /// conversation from memory; the saved session reloads it on demand. A
    /// task without a saved session keeps its conversation, as there is
    /// nowhere to reload it from.
    fn release_finished(&self, agent: &mut Agent) {
        {
            let mut log = self.log.lock().unwrap();
            if log.events.len() > MAX_DONE_LOG_EVENTS || log.bytes > MAX_DONE_LOG_BYTES {
                log.retain_tail(MAX_DONE_LOG_EVENTS, MAX_DONE_LOG_BYTES);
            }
        }
        self.persist_trajectory();
        if self.unloaded.load(Ordering::Acquire) {
            return;
        }
        let since = agent.conversation_len().saturating_sub(6);
        let reply = agent.last_text(since);
        *self.last_reply.lock().unwrap() = reply;
        let saved = {
            let recorder = self.recorder.lock().unwrap();
            recorder
                .as_ref()
                .is_some_and(|rec| !rec.meta().id.is_empty())
        };
        if saved && !self.snapshot_failed.load(Ordering::Acquire) && !agent.messages().is_empty() {
            agent.unload();
            self.unloaded.store(true, Ordering::Release);
        }
    }

    /// Writes the finished run's duration into the saved session header.
    fn record_elapsed(&self, seconds: u64) {
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_elapsed(seconds);
        }
    }

    /// Wait for the aborted turn to release the agent before saving its repaired history.
    pub async fn save_cancelled(&self) {
        let mut agent = self.agent.lock().await;
        self.ensure_loaded(&mut agent);
        if self.meta.lock().unwrap().status == Status::Cancelled {
            agent.finish_cancelled().await;
            self.show_delivered(&agent.preserve_pending_input());
            self.save(&agent);
            self.push_review();
            self.release_finished(&mut agent);
        }
    }

    /// Stops the running turn. Dropping its future kills running `bash`
    /// commands and foreground subagents; the agent repairs its history
    /// before the next turn. Background subagents carry on.
    pub fn cancel(&self) -> bool {
        self.stop(false)
    }

    pub fn interrupt_for_shutdown(&self) {
        self.stop(true);
        // Stopping executors publishes runtime changes. Those callbacks
        // snapshot meta too, so run them only outside the turn lock.
        self.shells.kill_all();
        self.runtime.mcp_tasks().stop_all();
        self.subagents.stop_all();
    }

    fn stop(&self, shutdown: bool) -> bool {
        let mut meta = self.meta.lock().unwrap();
        if let Some(handle) = meta.handle.take() {
            handle.abort();
        } else if meta.status != Status::Waiting {
            return false;
        }
        // With no active turn we only stop waiting. Background work has
        // its own cancellation controls and stays visible in the snapshot.
        let elapsed = meta
            .started
            .map(|started| unix_now().saturating_sub(started));
        meta.status = Status::Cancelled;
        meta.compacting = false;
        self.mark_in_progress(shutdown);
        meta.started = None;
        if let Some(seconds) = elapsed {
            meta.elapsed = seconds;
            self.record_elapsed(seconds);
        }
        self.push(json!({"type": "cancelled", "elapsed_seconds": elapsed.unwrap_or(0)}));
        self.push_status(&meta);
        drop(meta);
        {
            let mut log = self.log.lock().unwrap();
            if log.events.len() > MAX_DONE_LOG_EVENTS || log.bytes > MAX_DONE_LOG_BYTES {
                log.retain_tail(MAX_DONE_LOG_EVENTS, MAX_DONE_LOG_BYTES);
            }
        }
        self.persist_trajectory();
        if !shutdown {
            self.notify_parent(
                "cancelled",
                "The session's turn was cancelled before it finished.",
            );
        }
        true
    }
}

struct WebObserver<'a> {
    round: u64,
    task: &'a Task,
    phase: &'static str,
    received: usize,
    last_update: Instant,
    thinking_since: Option<Instant>,
}

impl<'a> WebObserver<'a> {
    fn new(task: &'a Task) -> Self {
        Self {
            task,
            round: 0,
            phase: "",
            received: 0,
            last_update: Instant::now(),
            thinking_since: None,
        }
    }

    fn measure(&self, mut event: Value, flush: bool) {
        event["round"] = json!(self.round);
        event["step"] = json!(self.round);
        if event.get("at").is_none() {
            event["at"] = json!(unix_now());
        }
        self.task.push(event);
        if flush {
            self.task.flush_incremental();
        }
    }

    // Keep progress metadata separate from opt-in thinking text.
    fn progress(&mut self, phase: &'static str) {
        if phase != "thinking" && self.phase == "thinking" {
            self.end_thinking();
        }
        if phase == "thinking" && self.thinking_since.is_none() {
            self.thinking_since = Some(Instant::now());
        }
        if phase == self.phase && self.last_update.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.phase = phase;
        self.last_update = Instant::now();
        self.task.push(json!({
            "type": "request_progress", "phase": phase, "received_bytes": self.received, "at": unix_now(),
        }));
    }

    /// Tells transcript viewers how long the finished reasoning took.
    fn end_thinking(&mut self) {
        let Some(since) = self.thinking_since.take() else {
            return;
        };
        // Let the next reasoning stretch start its own timer even if no
        // progress phase follows this end.
        self.phase = "";
        self.task.push(json!({
            "type": "thinking_end", "elapsed_seconds": since.elapsed().as_secs_f64(),
        }));
    }
}

impl Observer for WebObserver<'_> {
    fn on_request_end(&mut self, timing: &crate::agent::RequestTiming) {
        self.measure(timing.event(), false);
    }

    fn on_metrics(&mut self, event: Value) {
        self.round = event["round"].as_u64().unwrap_or(self.round);
        if event["type"] == "compact_skipped" {
            self.task.meta.lock().unwrap().compacting = false;
        }
        let flush = event["type"] != "round_start";
        self.measure(event, flush);
    }

    fn on_tool_call_timed(&mut self, id: &str, name: &str, input: &Value, at: u64) {
        let mut event = tool_call_event(Some(id), name, input);
        event["at"] = json!(at);
        self.measure(event, false);
    }

    fn on_tool_result_timed(
        &mut self,
        id: &str,
        name: &str,
        output: &ToolOutput,
        at: u64,
        duration: Duration,
    ) {
        let mut event = tool_result_event(
            Some(id),
            name,
            &output.content,
            output.images.clone(),
            output.is_error,
        );
        event["at"] = json!(at);
        event["duration_ms"] = json!(duration.as_millis());
        self.measure(event, false);
    }

    fn on_tool_call_nested(&mut self, parent: &str, id: &str, name: &str, input: &Value, at: u64) {
        let mut event = tool_call_event(Some(id), name, input);
        event["at"] = json!(at);
        event["parent"] = json!(parent);
        self.measure(event, false);
    }

    fn on_tool_result_nested(
        &mut self,
        parent: &str,
        id: &str,
        name: &str,
        output: &ToolOutput,
        at: u64,
        duration: Duration,
    ) {
        let mut event = tool_result_event(
            Some(id),
            name,
            &output.content,
            output.images.clone(),
            output.is_error,
        );
        event["at"] = json!(at);
        event["duration_ms"] = json!(duration.as_millis());
        event["parent"] = json!(parent);
        self.measure(event, false);
    }

    fn on_retry_start(&mut self, _attempt: u32, _max: u32) {
        self.end_thinking();
    }

    fn on_request_start(&mut self) {
        self.end_thinking();
        self.received = 0;
        self.phase = "";
        self.progress("waiting");
    }

    fn on_response_bytes(&mut self, bytes: usize) {
        self.received += bytes;
        self.progress(if self.phase == "waiting" {
            "receiving"
        } else {
            self.phase
        });
    }

    fn on_thinking_delta(&mut self, text: &str) {
        self.progress("thinking");
        if !text.is_empty() {
            self.task
                .push(serde_json::to_value(protocol::Thinking::delta(text)).unwrap());
        }
    }

    fn on_tool_input_start(&mut self, _: &str) {
        self.progress("tool_input");
    }

    fn on_tool_input_delta(&mut self, _: &str) {
        self.progress("tool_input");
    }

    fn on_delivered(&mut self, ids: &[u64]) {
        self.end_thinking();
        self.task.show_delivered(ids);
    }

    fn on_waiting(&mut self, tasks: &[String]) {
        self.end_thinking();
        let mut meta = self.task.meta.lock().unwrap();
        meta.status = if tasks.is_empty() {
            Status::Running
        } else {
            Status::Waiting
        };
        self.task
            .push(json!({"type": "waiting_tasks", "task_ids": tasks}));
        self.task.push_status(&meta);
    }

    fn on_text_delta(&mut self, text: &str) {
        self.progress("text");
        self.task
            .push(serde_json::to_value(protocol::Text::text(text)).unwrap());
    }

    fn on_text_end(&mut self) {
        self.end_thinking();
        self.task.push(protocol::text_end(Some(unix_now())));
    }

    fn on_tool_call(&mut self, name: &str, input: &Value) {
        self.end_thinking();
        self.task.push(tool_call_event(None, name, input));
    }

    fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
        self.task.push(tool_result_event(
            None,
            name,
            &output.content,
            output.images.clone(),
            output.is_error,
        ));
    }

    fn on_tool_call_id(&mut self, id: &str, name: &str, input: &Value) {
        self.task.push(tool_call_event(Some(id), name, input));
    }

    fn on_tool_result_id(&mut self, id: &str, name: &str, output: &ToolOutput) {
        self.task.push(tool_result_event(
            Some(id),
            name,
            &output.content,
            output.images.clone(),
            output.is_error,
        ));
    }

    fn on_compact_start_at(&mut self, at: u64) {
        self.task.meta.lock().unwrap().compacting = true;
        self.task.push(json!({"type": "compact_start", "at": at}));
    }

    fn on_instructions(&mut self, message: &str) {
        self.task.push(json!({"type":"note","text":message}));
    }

    fn on_hook(&mut self, message: &str) {
        self.task
            .push(serde_json::to_value(protocol::Hook::new(message)).unwrap());
    }

    fn on_compaction(&mut self, report: &crate::agent::Compaction) {
        self.task.meta.lock().unwrap().compacting = false;
        // Persist the summary request and report before waiting for the
        // first response with the shorter history.
        self.measure(report.event(), true);
    }

    fn on_compact_unneeded(&mut self) {
        self.task
            .push(json!({"type": "note", "text": "上次压缩后没有新内容，无需再次压缩"}));
    }

    fn on_context(&mut self, used: u64, window: u64) {
        self.task.set_context(used, window);
    }

    fn on_advisor_start(&mut self, model: &str) {
        self.task
            .push(serde_json::to_value(protocol::Advisor::new(model)).unwrap());
    }

    fn on_advisor_result(&mut self, outcome: &crate::llm::advisor::Outcome) {
        use crate::llm::advisor::Outcome;
        let advice = match outcome {
            Outcome::Advice(text) => Some(text.as_str()),
            _ => None,
        };
        let ok = !matches!(outcome, Outcome::Unavailable(_));
        self.task.push(json!({"type": "advisor_result", "summary": outcome.summary(), "advice": advice, "ok": ok}));
    }

    fn on_advisor_refused(&mut self, reason: &str) {
        self.task
            .push(json!({"type": "advisor_refused", "message": reason}));
    }

    fn on_retry_at(
        &mut self,
        error: &anyhow::Error,
        attempt: u32,
        max: u32,
        wait: Duration,
        at: u64,
    ) {
        self.end_thinking();
        let mut event = serde_json::to_value(
            protocol::Retry::seconds(
                &crate::llm::retry_reason(error),
                attempt,
                max,
                wait.as_secs(),
            )
            .with_at(at),
        )
        .unwrap();
        event["wait_ms"] = json!(wait.as_millis());
        self.measure(event, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Providers;
    use crate::settings::Settings;
    use crate::tools::ToolRegistry;

    fn test_task() -> Arc<Task> {
        let settings = Settings::parse(
            r#"{
                "providers": {"test": {
                    "protocol": "anthropic",
                    "base_url": "http://127.0.0.1:9",
                    "api_key": "test-key"
                }},
                "model": "test/model"
            }"#,
        )
        .unwrap();
        let providers = Providers::from_parts(&settings, &|_: &str| None).unwrap();
        let client = Client::new(providers).unwrap();
        let agent = Agent::new(client, ToolRegistry::new(), "system");
        Task::recording(
            1,
            "test".into(),
            None,
            FileTracker::default(),
            agent,
            Forks::default(),
            None,
            None,
            None,
            BrowserMode::Auto,
            None,
            false,
            super::super::sessions::Scope::new(),
        )
    }

    fn event(n: usize) -> Value {
        json!({"type": "text", "text": format!("event {n}")})
    }

    #[test]
    fn user_time_survives_replay_and_uses_saved_offset_for_legacy_prompts() {
        let messages = [
            crate::llm::Message::user(vec![
                json!({"type":"text","text":"<timestamp>1970-01-02 08:00:00 +08:00</timestamp>"}),
                json!({"type":"text","text":"first"}),
            ]),
            crate::llm::Message::user(vec![json!({"type":"text","text":"second"})]),
        ];
        let history = history_events(&messages, &BTreeMap::new(), &[]);
        assert_eq!(history[0]["at"], 86400);
        assert!(history[1].get("at").is_none());
        for at in [None, Some(86399)] {
            let mut observed = replay::Transcript::default();
            observed.push(user_event("first", vec![], vec![], vec![], Some(0), at));
            let merged = observed.merge(history.clone(), false);
            assert_eq!(merged[0]["at"], at.unwrap_or(86400));
            assert!(merged[1].get("at").is_none());
        }
    }

    async fn read(task: &Arc<Task>, from: usize, count: usize) -> Vec<Sequenced> {
        use futures::{StreamExt, TryStreamExt};
        tokio::time::timeout(
            Duration::from_secs(5),
            task.subscribe(from).take(count).try_collect(),
        )
        .await
        .unwrap()
        .unwrap()
    }

    #[tokio::test]
    async fn compacting_status_follows_compaction_events() {
        let task = test_task();
        let mut observer = WebObserver::new(&task);
        observer.on_compact_start_at(1);
        assert_eq!(task.summary()["compacting"], true);

        let report = crate::agent::Compaction {
            before: 100,
            after: 10,
            trigger: "auto".into(),
            duration_ms: 1,
            overflow_retries: 0,
            usage: None,
            at: None,
        };
        observer.on_compaction(&report);
        assert_eq!(task.summary()["compacting"], false);

        observer.on_compact_start_at(2);
        observer.on_metrics(json!({"type": "compact_skipped", "round": 1}));
        assert_eq!(task.summary()["compacting"], false);
    }

    #[tokio::test]
    async fn streaming_flood_keeps_prompts_and_tools_even_with_agent_locked() {
        let task = test_task();
        let mut agent = task.agent.lock().await;
        agent.restore(vec![crate::llm::Message::user(vec![
            json!({"type":"text","text":"earlier prompt"}),
        ])]);
        task.replay(&agent);
        assert!(
            task.trajectory_events().unwrap().is_empty(),
            "replay was persisted"
        );
        task.push(json!({"type":"user","text":"new prompt","turn":1}));
        task.push(json!({"type":"tool_call","id":"c","name":"code","input":{}}));
        task.push(json!({"type":"tool_call","id":"n","parent":"c","name":"read","input":{}}));
        task.push(json!({"type":"permission","id":7,"tool":"read"}));
        for n in 0..MAX_LOG_EVENTS * 3 {
            task.push(json!({"type":"thinking","text":n.to_string()}));
        }
        task.push(json!({"type":"permission_answered","id":7}));
        task.push(json!({"type":"tool_result","id":"n","parent":"c","name":"read","content":"ok"}));
        task.push(json!({"type":"tool_result","id":"c","name":"code","content":"ok"}));
        let total = task.log.lock().unwrap().next_seq();
        task.log.lock().unwrap().retain_tail(0, 0);
        let seen = read(&task, 0, total).await;
        assert!(seen.iter().enumerate().all(|(n, e)| e.seq == n));
        for text in ["earlier prompt", "new prompt"] {
            assert_eq!(seen.iter().filter(|e| e.data.contains(text)).count(), 1);
        }
        assert_eq!(
            seen.iter().filter(|e| e.thinking).count(),
            MAX_LOG_EVENTS * 3
        );
        let kinds: Vec<_> = seen
            .iter()
            .filter(|e| !e.thinking)
            .map(|e| serde_json::from_str::<Value>(&e.data).unwrap()["type"].clone())
            .collect();
        assert_eq!(
            &kinds[kinds.len() - 7..],
            &[
                "user",
                "tool_call",
                "tool_call",
                "permission",
                "permission_answered",
                "tool_result",
                "tool_result"
            ]
        );
        assert_eq!(task.next_prompt_turn(), 2);
        assert_eq!(task.summary()["event_seq"], total);
    }

    #[tokio::test]
    async fn subscriptions_share_ids_and_recover_broadcast_lag_without_a_reset() {
        use futures::{StreamExt, TryStreamExt};
        let task = test_task();
        let total = MAX_LOG_EVENTS * 4 + 71;
        for n in 0..100 {
            task.push(event(n));
        }
        let lagging = task.subscribe(89);
        for n in 100..total {
            task.push(event(n));
        }
        assert!(task.log.lock().unwrap().events.len() <= MAX_LOG_EVENTS);
        let a = lagging.take(total - 89).try_collect::<Vec<_>>();
        let b = read(&task, 89, total - 89);
        let (a, b) = tokio::time::timeout(Duration::from_secs(5), futures::future::join(a, b))
            .await
            .unwrap();
        for (i, (left, right)) in a.unwrap().iter().zip(b).enumerate() {
            assert_eq!(left.seq, 89 + i);
            assert_eq!(left.seq, right.seq);
            assert_eq!(left.data, right.data);
            assert_eq!(&*left.data, event(left.seq).to_string());
        }
        assert_eq!(task.summary()["event_seq"], total);
        let live = task.subscribe(total);
        task.push(event(total));
        assert_eq!(
            live.take(1).try_collect::<Vec<_>>().await.unwrap()[0].seq,
            total
        );
    }

    #[tokio::test]
    async fn over_byte_budget_keeps_one_copy_of_each_call_and_result() {
        let task = test_task();
        let big = "读\n".repeat(log::MAX_LOG_BYTES / 8 + 1);
        for n in 0..4 {
            task.push(json!({"type":"tool_call", "id":n, "name":"read", "input":{}}));
            task.push(json!({"type":"tool_result", "id":n, "name":"read", "content":big}));
        }
        assert!(task.log.lock().unwrap().bytes <= log::MAX_LOG_BYTES);
        let seen = read(&task, 0, 8).await;
        for (i, event) in seen.iter().enumerate() {
            let value: Value = serde_json::from_str(&event.data).unwrap();
            assert_eq!(value["id"], i / 2);
            if i % 2 == 1 {
                assert_eq!(value["content"], big);
            }
        }
        // A cursor between a call and its result is a valid resume point.
        assert_eq!(read(&task, 3, 1).await[0].data, seen[3].data);
    }

    #[tokio::test]
    async fn finished_task_trims_memory_but_replays_all_rows_and_keeps_summary() {
        let task = test_task();
        let total = MAX_DONE_LOG_EVENTS + 200;
        for n in 0..total {
            task.push(event(n));
        }
        task.release_finished(&mut *task.agent.lock().await);
        {
            let log = task.log.lock().unwrap();
            assert!(log.events.len() <= MAX_DONE_LOG_EVENTS);
            assert!(log.bytes <= MAX_DONE_LOG_BYTES);
            assert_eq!(log.next_seq(), total);
        }
        let seen = read(&task, 0, total).await;
        assert_eq!(seen[0].seq, 0);
        assert_eq!(seen[total - 1].seq, total - 1);
        assert_eq!(task.summary()["event_seq"], total);
    }

    #[tokio::test]
    async fn reset_drops_earlier_pages_but_keeps_monotonic_ids() {
        let task = test_task();
        for n in 0..MAX_LOG_EVENTS + 1 {
            task.push(event(n));
        }
        task.push(json!({"type":"reset"}));
        task.push(event(88));
        let seen = read(&task, 0, 2).await;
        assert_eq!(seen[0].seq, MAX_LOG_EVENTS + 1);
        assert!(seen[0].data.contains("reset"));
        assert_eq!(seen[1].seq, MAX_LOG_EVENTS + 2);
        assert_eq!(&*seen[1].data, event(88).to_string());
    }

    fn recorded_task(store: &Store) -> Arc<Task> {
        let settings = Settings::parse(
            r#"{
                "providers": {"test": {
                    "protocol": "anthropic",
                    "base_url": "http://127.0.0.1:9",
                    "api_key": "test-key"
                }},
                "model": "test/model"
            }"#,
        )
        .unwrap();
        let providers = Providers::from_parts(&settings, &|_: &str| None).unwrap();
        let client = Client::new(providers).unwrap();
        let agent = Agent::new(client, ToolRegistry::new(), "system");
        let task = Task::new(
            1,
            "child".into(),
            None,
            FileTracker::default(),
            agent,
            Forks::default(),
            None,
            None,
            Some(store.clone()),
            BrowserMode::Auto,
            None,
            false,
            super::super::sessions::Scope::new(),
        );
        let id = task.session_id().unwrap();
        let meta = crate::session::Meta {
            id,
            archived: false,
            cwd: std::env::current_dir().unwrap().display().to_string(),
            title: "child".into(),
            model: "test/model".into(),
            system: None,
            tools: None,
            effort: None,
            browser_mode: None,
            project_id: None,
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 0,
            updated: 0,
            messages: 1,
            elapsed: 0,
            worktree: None,
        };
        store
            .save(
                &meta,
                &[crate::llm::Message::user(vec![
                    json!({"type":"text","text":"hi"}),
                ])],
            )
            .unwrap();
        task
    }

    #[test]
    fn notify_parent_saves_a_completion_when_the_parent_is_not_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.db");
        let store = crate::storage::open(
            &path,
            std::env::current_dir().unwrap().display().to_string(),
        )
        .unwrap();
        let child = recorded_task(&store);
        let child_id = child.session_id().unwrap();
        let cwd = std::env::current_dir().unwrap().display().to_string();
        let parent_id = crate::session::new_id();
        let parent_meta = crate::session::Meta {
            id: parent_id.clone(),
            archived: false,
            cwd: cwd.clone(),
            title: "parent".into(),
            model: "test/model".into(),
            system: None,
            tools: None,
            effort: None,
            browser_mode: None,
            project_id: None,
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 0,
            updated: 0,
            messages: 1,
            elapsed: 0,
            worktree: None,
        };
        store
            .save(
                &parent_meta,
                &[crate::llm::Message::user(vec![
                    json!({"type":"text","text":"parent"}),
                ])],
            )
            .unwrap();
        child
            .recorder
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .set_parent_session(Some(parent_id.clone()));
        child.notify_parent("completed", "done");
        let pending = store.pending_inputs(&parent_id).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].1[0]["text"]
                .as_str()
                .unwrap()
                .contains(&child_id),
            true
        );

        // A second identical completion does not queue the report twice.
        child.notify_parent("completed", "done");
        assert_eq!(store.pending_inputs(&parent_id).unwrap().len(), 1);
    }
}
