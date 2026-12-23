//! Tasks: agent conversations that run in the background of the web server.
//!
//! Each task owns an [`Agent`] and an append-only event log. Turns run on a
//! spawned tokio task; every observer callback becomes an event that is
//! appended to the log and broadcast to live subscribers, so a browser can
//! replay a task from any point and then follow it.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::task::AbortHandle;

use crate::agent::{Agent, Inbox, Observer};
use crate::extensions::hooks::{Event, Hooks};
use crate::extensions::skills::Skill;
use crate::llm::{Client, Effort};
use crate::security::permissions::{Answer, Asker, Request};
use crate::session::{self, Recorder, Store};
use crate::subagent::worktree::Worktree;
use crate::subagent::{AgentDef, Forks, Subagents};
use crate::tools::shells::Shells;
use crate::tools::{FileTracker, ToolOutput};

/// Tool results are cut to this many bytes in events; the model still gets
/// the full result.
const MAX_EVENT_RESULT_BYTES: usize = 20_000;
/// How long a task waits idle after a turn before Notification hooks hear
/// that it does.
const IDLE_NOTICE: Duration = Duration::from_secs(60);

/// Seconds since the Unix epoch, for the UI's timestamps.
fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// How full the context window is, as the UI shows it.
fn context_json(used: u64, window: u64) -> Value {
    let used_percentage = if window == 0 { 0 } else { used.saturating_mul(100) / window };
    json!({
        "used_tokens": used,
        "context_window_size": window,
        "used_percentage": used_percentage,
    })
}

fn context_event(used: u64, window: u64) -> Value {
    let mut event = context_json(used, window);
    event["type"] = json!("context");
    event
}

/// A serialized event with its sequence number in the task's log. Events
/// are serialized once and shared by the log and every subscriber.
#[derive(Clone)]
pub struct Sequenced {
    pub seq: usize,
    pub data: Arc<str>,
    pub thinking: bool,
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
    /// Compacting the conversation (`/compact`), with what to focus on.
    Compact(Option<String>),
    /// Render inside the task so a permission event can be answered over SSE.
    Skill(Box<Skill>, String, Vec<Value>),
}

struct Meta {
    status: Status,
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
}

pub struct Task {
    pub id: u64,
    pub title: String,
    /// The subagent type the task was dispatched to; `None` for the main agent.
    pub def: Option<AgentDef>,
    /// Files this task's agent has read, for its `write` tool.
    pub files: FileTracker,
    created: u64,
    pub agent: tokio::sync::Mutex<Agent>,
    /// The agent's subagents and inbox, reachable while a turn holds the agent.
    pub subagents: Arc<Subagents>,
    shells: Arc<Shells>,
    inbox: Arc<Inbox>,
    forks: Forks,
    /// The agent's hooks, for telling them the task waits.
    hooks: Hooks,
    meta: Mutex<Meta>,
    log: Mutex<Vec<Sequenced>>,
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
    /// The git worktree a task started with `worktree: true` works in.
    worktree: Option<Worktree>,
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

/// The events that show `messages`, a conversation saved or rewound, as the
/// live ones showed it.
pub fn history_events(messages: &[crate::llm::Message]) -> Vec<Value> {
    let results: std::collections::HashMap<&str, &Value> = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| b["type"] == "tool_result")
        .filter_map(|b| Some((b["tool_use_id"].as_str()?, b)))
        .collect();
    let mut events = Vec::new();
    for message in messages {
        if crate::agent::is_compacted(message) {
            events.push(json!({"type": "note", "text": "✻ 会话在这里压缩过"}));
            continue;
        }
        if message.role == "user" {
            if message.content.iter().any(|b| b["type"] == "tool_result") {
                continue;
            }
            let prompt = message.content.iter().rev().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str())
                .find(|t| !t.starts_with('<') && *t != crate::agent::INTERRUPTED);
            if let Some(prompt) = prompt {
                let images = media_blocks(message.content.iter());
                events.push(json!({"type": "user", "text": prompt, "attachments": [], "warnings": [], "images": images}));
            }
            continue;
        }
        for block in &message.content {
            match block["type"].as_str() {
                // Only provider-visible text, never signatures, redacted blocks or encrypted data.
                Some("thinking") | Some("openai_reasoning") => {
                    let text = if block["type"] == "thinking" {
                        block["thinking"].as_str().unwrap_or_default().to_owned()
                    } else {
                        block["item"]["summary"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|part| part["type"] == "summary_text")
                            .filter_map(|part| part["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n\n")
                    };
                    if !text.trim().is_empty() {
                        events.push(json!({"type": "thinking", "text": text, "complete": true}));
                    }
                }
                Some("text") => {
                    events.push(json!({"type": "text", "text": block["text"]}));
                    events.push(json!({"type": "text_end"}));
                }
                Some("tool_use") => {
                    let (id, name) = (block["id"].as_str().unwrap_or_default(), block["name"].as_str().unwrap_or_default());
                    events.push(json!({"type": "tool_call", "id": id, "name": name, "input": block["input"]}));
                    if let Some(result) = results.get(id) {
                        let text = crate::tools::result_text(&result["content"]);
                        let content = crate::tools::truncate(&text, MAX_EVENT_RESULT_BYTES);
                        let images = tool_images(&result["content"]);
                        events.push(json!({"type": "tool_result", "id": id, "name": name, "content": content, "images": images, "is_error": result["is_error"] == true}));
                    }
                }
                _ => {}
            }
        }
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
    async fn question(&self, request: &crate::tools::question::Request, agent: Option<&str>) -> Option<crate::tools::question::Answer> {
        let task = self.0.upgrade()?;
        let id = task.next_question.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        task.user_questions.lock().unwrap().insert(id, PendingQuestion { request: request.clone(), answer: tx });
        task.push(json!({"type": "user_question", "id": id, "request": request, "agent": agent}));
        drop(task);
        struct Forget(Weak<Task>, u64);
        impl Drop for Forget {
            fn drop(&mut self) {
                if let Some(task) = self.0.upgrade()
                    && task.user_questions.lock().unwrap().remove(&self.1).is_some()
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
        let id = task.next_question.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
        drop(task);
        // Unanswered when the call is dropped: the question goes.
        struct Forget(Weak<Task>, u64);
        impl Drop for Forget {
            fn drop(&mut self) {
                if let Some(task) = self.0.upgrade()
                    && task.questions.lock().unwrap().remove(&self.1).is_some()
                {
                    task.push(json!({"type": "permission_answered", "id": self.1, "answer": "dropped"}));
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
    pub fn new(
        id: u64,
        title: String,
        def: Option<AgentDef>,
        files: FileTracker,
        agent: Agent,
        forks: Forks,
        worktree: Option<Worktree>,
    ) -> Arc<Self> {
        let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
        let recorder = Store::default_location().map(|store| Recorder::new(store, cwd));
        Self::recording(id, title, def, files, agent, forks, recorder, worktree)
    }

    /// A task for `agent` that goes on with the saved conversation `meta`,
    /// which `agent` holds.
    pub fn resumed(id: u64, files: FileTracker, agent: Agent, forks: Forks, store: Store, meta: session::Meta) -> Arc<Self> {
        let title = if meta.title.is_empty() { "(untitled)".to_string() } else { meta.title.clone() };
        let elapsed = meta.elapsed;
        let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
        let recorder = Recorder::new(store, cwd);
        recorder.resume(meta);
        let task = Self::recording(id, title, None, files, agent, forks, Some(recorder), None);
        {
            let mut meta = task.meta.lock().unwrap();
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
    ) -> Arc<Self> {
        if let Some(rec) = &recorder {
            // Titled from the start, for the saves made while a turn runs.
            if rec.meta().title.is_empty() {
                rec.set_title(&title);
            }
            agent.set_autosave(Some(rec.autosave()));
            agent.hooks().set_session(&rec.meta().id, Some(rec.file()));
            agent.file_history().set_dir(crate::session::checkpoint::session_dir(&rec.meta().id));
        }
        let created = unix_now();
        let (context_used, context_window) = (agent.context_tokens(), agent.context_window());
        let meta = Meta {
            status: Status::Idle,
            model: agent.model().to_string(),
            effort: agent.client().effort_override().map(|e| e.as_str().to_string()),
            subagent_model: agent.client().subagent_model().map(str::to_string),
            context_used,
            context_window,
            turns: 0,
            started: None,
            elapsed: 0,
            handle: None,
        };
        Arc::new_cyclic(|task: &Weak<Task>| {
            let events = task.clone();
            agent.subagents().set_reporter(Arc::new(move |event: &Value| {
                if let Some(task) = events.upgrade() {
                    task.push(event.clone());
                }
            }));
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
                title,
                def,
                files,
                created,
                subagents: agent.subagents().clone(),
                shells: agent.shells().clone(),
                inbox: agent.inbox().clone(),
                forks,
                hooks: agent.hooks().clone(),
                agent: tokio::sync::Mutex::new(agent),
                meta: Mutex::new(meta),
                log: Mutex::new(Vec::new()),
                tx: broadcast::channel(1024).0,
                permissions,
                questions: Mutex::new(std::collections::BTreeMap::new()),
                user_questions: Mutex::new(std::collections::BTreeMap::new()),
                next_question: std::sync::atomic::AtomicU64::new(1),
                recorder: Mutex::new(recorder),
                worktree,
            }
        })
    }

    /// The saved session the task records to.
    pub fn session_id(&self) -> Option<String> {
        self.recorder.lock().unwrap().as_ref().map(|rec| rec.meta().id.clone())
    }

    /// Saves the conversation, and its checkpoints, as they are now.
    fn save(&self, agent: &Agent) {
        let mut recorder = self.recorder.lock().unwrap();
        let Some(rec) = recorder.as_mut() else { return };
        if rec.meta().title.is_empty() {
            rec.set_title(&self.title);
        }
        if let Err(e) = rec.save(agent.messages(), agent.model()).and_then(|()| agent.file_history().save()) {
            drop(recorder);
            self.push(json!({"type": "hook", "message": format!("the conversation was not saved: {e:#}")}));
        }
    }

    /// Shows the conversation `agent` holds now from the start: a `reset`
    /// event, which clears what the UI shows, then its messages as events.
    pub fn replay(&self, agent: &Agent) {
        self.push(json!({"type": "reset"}));
        for event in history_events(agent.messages()) {
            self.push(event);
        }
        self.push_context(agent);
    }

    /// The prompts the conversation can go back to before, the most recent
    /// first.
    pub fn checkpoints(&self, agent: &Agent) -> Vec<Value> {
        agent.file_history().checkpoints().iter().rev().map(|c| json!({
            "message": c.message,
            "prompt": c.prompt,
            "time": c.time,
            "files": c.files.len(),
        })).collect()
    }

    /// Goes back to before the prompt at `message` (`agent` is the task's,
    /// locked): the files `edit` and `write` changed since, with `code`,
    /// and the conversation, with `conversation`, whose prompt comes back.
    pub fn rewind(&self, agent: &mut Agent, message: usize, code: bool, conversation: bool) -> anyhow::Result<Option<String>> {
        if !agent.file_history().checkpoints().iter().any(|c| c.message == message) {
            anyhow::bail!("there is no prompt to go back to there");
        }
        if code {
            let changes = agent.file_history().changes(message)?;
            crate::session::checkpoint::restore(&changes)?;
            self.push(json!({"type": "hook", "message": format!("restored {} files as they were before that prompt", changes.len())}));
        }
        let prompt = if conversation { agent.rewind(message) } else { None };
        if prompt.is_some() {
            self.replay(agent);
        }
        self.save(agent);
        Ok(prompt)
    }

    /// Answers question `id` about a tool call; false if nothing waits
    /// for it.
    pub fn answer(&self, id: u64, answer: Answer) -> bool {
        let Some(tx) = self.questions.lock().unwrap().remove(&id) else { return false };
        let name = match &answer {
            Answer::Allow => "allow",
            Answer::AllowAlways => "always",
            Answer::Deny(_) => "deny",
        };
        self.push(json!({"type": "permission_answered", "id": id, "answer": name}));
        tx.send(answer).is_ok()
    }

    pub fn answer_question(&self, id: u64, answer: crate::tools::question::Answer) -> Result<bool, &'static str> {
        let mut pending = self.user_questions.lock().unwrap();
        let Some(question) = pending.get(&id) else { return Ok(false) };
        question.request.validate_answer(&answer)?;
        let (status, shown) = match &answer {
            crate::tools::question::Answer::Selected { index } => ("selected", Some(question.request.options[*index].label.clone())),
            crate::tools::question::Answer::Custom { text } => ("custom", Some(text.clone())),
            crate::tools::question::Answer::Cancelled {} => ("cancelled", None),
        };
        let question = pending.remove(&id).unwrap();
        drop(pending);
        self.push(json!({"type": "user_question_answered", "id": id, "status": status, "answer": shown}));
        Ok(question.answer.send(answer).is_ok())
    }

    /// Whether a turn runs or background work waits for it, as the desktop's
    /// 任务 list shows: deleting the task would stop that work.
    pub fn is_active(&self) -> bool {
        matches!(self.meta.lock().unwrap().status, Status::Running | Status::Waiting)
    }

    pub fn summary(&self) -> Value {
        // Event producers that update status and append an event take `meta`
        // before `log`. Read them in the same order so a finished status and
        // its final event sequence stay in one consistent snapshot.
        let meta = self.meta.lock().unwrap();
        let event_seq = self.log.lock().unwrap().len();
        // The pending maps are the source of truth. A task may still have
        // other calls running while one request waits for the user, so its
        // overall status does not necessarily change to `waiting`. RAII
        // guards in WebAsker remove entries after answers or cancellation.
        let pending_permission_ids: Vec<u64> = self.questions.lock().unwrap().keys().copied().collect();
        let pending_question_ids: Vec<u64> = self.user_questions.lock().unwrap().keys().copied().collect();
        let pending_permissions = pending_permission_ids.len();
        let pending_questions = pending_question_ids.len();
        json!({
            "id": self.id,
            "title": self.title,
            "agent": self.def.as_ref().map_or("main", |d| d.name.as_str()),
            "model": meta.model,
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
            "turns": meta.turns,
            "created": self.created,
            "started": meta.started.unwrap_or(0),
            "elapsed": meta.elapsed,
            "active": meta.handle.is_some(),
            "pending_tasks": self.subagents.running_in_background() + self.shells.pending(),
            "permission_mode": self.permissions.mode().as_str(),
            "session_id": self.session_id(),
            "worktree": self.worktree.as_ref().map(Worktree::summary),
            "context": context_json(meta.context_used, meta.context_window),
        })
    }

    /// The task's current model resolved on `client`'s providers, or
    /// `client` itself if that model no longer resolves.
    pub fn current_client(&self, client: &Client) -> Client {
        let model = self.meta.lock().unwrap().model.clone();
        client.switch(&model).unwrap_or_else(|_| client.clone())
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
        self.push(json!({"type": "effort", "effort": shown, "resolved": resolved}));
    }

    /// Chooses the subagent model for this task, or follows the main model
    /// with `None`, as the CLI's `/model` subagent tab does.
    pub fn set_subagent_model(&self, agent: &mut Agent, model: Option<&str>) -> Result<(), String> {
        let mut client = agent.client().clone();
        client.set_subagent_model(model).map_err(|e| format!("{e:#}"))?;
        let resolved = client.subagent_model().map(str::to_string);
        agent.set_client(client);
        self.meta.lock().unwrap().subagent_model = resolved.clone();
        self.push(json!({"type": "subagent_model", "model": resolved}));
        Ok(())
    }

    /// Records and broadcasts how full `agent`'s context window is.
    fn push_context(&self, agent: &Agent) {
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

    /// Appends an event and broadcasts it with its sequence number.
    pub fn push(&self, event: Value) {
        let thinking = event["type"] == "thinking";
        let data = event.to_string().into();
        let mut log = self.log.lock().unwrap();
        let event = Sequenced {
            seq: log.len(),
            data,
            thinking,
        };
        log.push(event.clone());
        let _ = self.tx.send(event);
    }

    /// Events from sequence number `from` on, plus a receiver for later ones.
    /// Taken under the log lock, so nothing falls between the two.
    pub fn subscribe(&self, from: usize) -> (Vec<Sequenced>, broadcast::Receiver<Sequenced>) {
        let log = self.log.lock().unwrap();
        let backlog = log.get(from..).unwrap_or_default().to_vec();
        (backlog, self.tx.subscribe())
    }

    fn push_status(&self, meta: &Meta) {
        self.push(json!({
            "type": "status",
            "status": meta.status.as_str(),
            "model": meta.model,
            "active": meta.handle.is_some(),
            "started": meta.started.unwrap_or(0),
            "elapsed": meta.elapsed,
        }));
    }

    /// Starts a turn in the background. `user` is the event describing the
    /// user's message. Fails if a turn is already running.
    pub fn start_turn(self: &Arc<Self>, content: Vec<Value>, user: Value) -> Result<(), &'static str> {
        self.start(Work::Turn(content), user)
    }

    /// Steering a running turn must wake a wait rather than start a second
    /// model request concurrently. Other work keeps its normal busy check.
    pub fn send(self: &Arc<Self>, work: Work, user: Value) -> Result<(), &'static str> {
        let meta = self.meta.lock().unwrap();
        if meta.handle.is_some() && let Work::Turn(content) = work {
            self.push(user);
            drop(meta);
            self.inbox.push_content(content, true);
            return Ok(());
        }
        drop(meta);
        self.start(work, user)
    }

    /// Starts `work` in the background, like [`Task::start_turn`].
    pub fn start(self: &Arc<Self>, work: Work, user: Value) -> Result<(), &'static str> {
        let mut meta = self.meta.lock().unwrap();
        if meta.handle.is_some() {
            return Err("the task is still running; wait for it or cancel it");
        }
        meta.status = Status::Running;
        meta.turns += 1;
        if meta.started.is_none() {
            meta.started = Some(unix_now());
            meta.elapsed = 0;
        }
        // A `/command` as typed, for the checkpoints and hooks.
        let command = user["text"].as_str().filter(|t| t.starts_with('/')).map(String::from);
        self.push(user);
        self.push_status(&meta);

        let task = self.clone();
        let run = async move {
            let mut agent = task.agent.lock().await;
            let observer = &mut WebObserver::new(&task);
            let turn = Box::pin(async {
                match work {
                    Work::Turn(content) => {
                        if let Some(command) = &command {
                            agent.set_prompt_label(command);
                        }
                        agent.run_turn(content, observer).await
                    }
                    Work::Compact(focus) => agent.compact(focus.as_deref(), observer).await,
                    Work::Skill(skill, args, content) => {
                        if let Some(command) = &command { agent.set_prompt_label(command); }
                        agent.queue_skill(skill, args, task.forks.clone());
                        agent.run_turn(content, observer).await
                    }
                }
            });
            let result = if let Some(tree) = task.worktree.as_ref() {
                crate::subagent::worktree::scope(tree, turn).await
            } else {
                turn.await
            };
            agent.finish_cancelled().await;
            task.push_context(&agent);
            task.finish(result, &agent);
            drop(agent);
            // Reports that arrived as the turn ended get a turn of their own.
            task.wake();
        };
        // Holding `meta` until the handle is stored keeps `finish` (which
        // takes the same lock) from running first.
        meta.handle = Some(tokio::spawn(run).abort_handle());
        Ok(())
    }

    /// Starts a turn for what waits in the agent's inbox, such as a
    /// background subagent's report, unless a turn is running: that one
    /// takes it along.
    fn wake(self: &Arc<Self>) {
        if self.inbox.wants_turn() {
            let _ = self.start_turn(Vec::new(), json!({"type": "wake"}));
        }
    }

    fn finish(self: &Arc<Self>, result: anyhow::Result<()>, agent: &Agent) {
        let mut meta = self.meta.lock().unwrap();
        meta.handle = None;
        if self.hooks.has(Event::Notification) {
            let (task, turns) = (Arc::downgrade(self), meta.turns);
            tokio::spawn(async move {
                tokio::time::sleep(IDLE_NOTICE).await;
                let Some(task) = task.upgrade() else { return };
                let (idle, model) = {
                    let meta = task.meta.lock().unwrap();
                    (meta.turns == turns && meta.status == Status::Idle, meta.model.clone())
                };
                if idle {
                    let message = format!("The task \"{}\" is waiting for your input", task.title);
                    task.hooks.notification("idle_prompt", &message, &model).await;
                }
            });
        }
        let elapsed = meta.started.map(|started| unix_now().saturating_sub(started)).unwrap_or(0);
        match result {
            Ok(()) => {
                let pending = self.subagents.running_in_background() + self.shells.pending();
                let waiting = pending > 0 || self.inbox.wants_turn();
                meta.status = if waiting { Status::Waiting } else { Status::Idle };
                if waiting {
                    self.save(agent);
                    self.push(json!({"type": "waiting", "pending_tasks": pending}));
                } else {
                    meta.started = None;
                    meta.elapsed = elapsed;
                    self.record_elapsed(elapsed);
                    self.save(agent);
                    self.push(json!({"type": "done", "pending_tasks": pending, "elapsed_seconds": elapsed}));
                }
            }
            Err(e) => {
                meta.status = Status::Error;
                meta.started = None;
                meta.elapsed = elapsed;
                self.record_elapsed(elapsed);
                self.save(agent);
                self.push(json!({"type": "error", "message": format!("{e:#}"), "elapsed_seconds": elapsed}));
            }
        }
        self.push_status(&meta);
    }

    /// Writes the finished run's duration into the saved session header.
    fn record_elapsed(&self, seconds: u64) {
        if let Some(rec) = self.recorder.lock().unwrap().as_ref() {
            rec.set_elapsed(seconds);
        }
    }

    /// Stops the running turn. Dropping its future kills running `bash`
    /// commands and foreground subagents; the agent repairs its history
    /// before the next turn. Background subagents carry on.
    pub fn cancel(&self) -> bool {
        let mut meta = self.meta.lock().unwrap();
        if let Some(handle) = meta.handle.take() {
            handle.abort();
        } else if meta.status == Status::Waiting {
            self.shells.stop_pending();
            self.subagents.stop_all();
        } else { return false; }
        let elapsed = meta.started.map(|started| unix_now().saturating_sub(started));
        meta.status = Status::Cancelled;
        meta.started = None;
        if let Some(seconds) = elapsed {
            meta.elapsed = seconds;
            self.record_elapsed(seconds);
        }
        self.push(json!({"type": "cancelled", "elapsed_seconds": elapsed.unwrap_or(0)}));
        self.push_status(&meta);
        true
    }
}

struct WebObserver<'a> {
    task: &'a Task,
    phase: &'static str,
    received: usize,
    last_update: Instant,
}

impl<'a> WebObserver<'a> {
    fn new(task: &'a Task) -> Self {
        Self { task, phase: "", received: 0, last_update: Instant::now() }
    }

    // Keep progress metadata separate from opt-in thinking text.
    fn progress(&mut self, phase: &'static str) {
        if phase == self.phase && self.last_update.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.phase = phase;
        self.last_update = Instant::now();
        self.task.push(json!({
            "type": "request_progress", "phase": phase, "received_bytes": self.received, "at": unix_now(),
        }));
    }
}

impl Observer for WebObserver<'_> {
    fn on_request_start(&mut self) {
        self.received = 0;
        self.phase = "";
        self.progress("waiting");
    }

    fn on_response_bytes(&mut self, bytes: usize) {
        self.received += bytes;
        self.progress(if self.phase == "waiting" { "receiving" } else { self.phase });
    }

    fn on_thinking_delta(&mut self, text: &str) {
        self.progress("thinking");
        if !text.is_empty() {
            self.task.push(json!({"type": "thinking", "text": text}));
        }
    }

    fn on_tool_input_start(&mut self, _: &str) {
        self.progress("tool_input");
    }

    fn on_tool_input_delta(&mut self, _: &str) {
        self.progress("tool_input");
    }

    fn on_waiting(&mut self, tasks: &[String]) {
        let mut meta = self.task.meta.lock().unwrap();
        meta.status = if tasks.is_empty() { Status::Running } else { Status::Waiting };
        self.task.push(json!({"type": "waiting_tasks", "task_ids": tasks}));
        self.task.push_status(&meta);
    }

    fn on_text_delta(&mut self, text: &str) {
        self.progress("text");
        self.task.push(json!({"type": "text", "text": text}));
    }

    fn on_text_end(&mut self) {
        self.task.push(json!({"type": "text_end"}));
    }

    fn on_tool_call(&mut self, name: &str, input: &Value) {
        self.task.push(json!({"type": "tool_call", "name": name, "input": input}));
    }

    fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
        let content = crate::tools::truncate(&output.content, MAX_EVENT_RESULT_BYTES);
        self.task.push(json!({"type": "tool_result", "name": name, "content": content, "images": output.images, "is_error": output.is_error}));
    }

    fn on_tool_call_id(&mut self, id: &str, name: &str, input: &Value) {
        self.task.push(json!({"type": "tool_call", "id": id, "name": name, "input": input}));
    }

    fn on_tool_result_id(&mut self, id: &str, name: &str, output: &ToolOutput) {
        let content = crate::tools::truncate(&output.content, MAX_EVENT_RESULT_BYTES);
        self.task.push(json!({"type": "tool_result", "id": id, "name": name, "content": content, "images": output.images, "is_error": output.is_error}));
    }

    fn on_compact_start(&mut self) {
        self.task.push(json!({"type": "compact_start"}));
    }

    fn on_hook(&mut self, message: &str) {
        self.task.push(json!({"type": "hook", "message": message}));
    }

    fn on_compact_end(&mut self, before: u64, after: u64) {
        self.task.push(json!({"type": "compact", "before": before, "after": after}));
    }

    fn on_context(&mut self, used: u64, window: u64) {
        self.task.set_context(used, window);
    }

    fn on_advisor_start(&mut self, model: &str) {
        self.task.push(json!({"type": "advisor", "model": model}));
    }

    fn on_advisor_result(&mut self, outcome: &crate::llm::advisor::Outcome) {
        use crate::llm::advisor::Outcome;
        let advice = match outcome { Outcome::Advice(text) => Some(text.as_str()), _ => None };
        let ok = !matches!(outcome, Outcome::Unavailable(_));
        self.task.push(json!({"type": "advisor_result", "summary": outcome.summary(), "advice": advice, "ok": ok}));
    }

    fn on_advisor_refused(&mut self, reason: &str) {
        self.task.push(json!({"type": "advisor_refused", "message": reason}));
    }

    fn on_retry(&mut self, error: &anyhow::Error, attempt: u32, max: u32, wait: Duration) {
        self.task.push(json!({
            "type": "retry",
            "message": crate::llm::retry_reason(error),
            "attempt": attempt,
            "max": max,
            "wait": wait.as_secs(),
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Providers;
    use crate::llm::config::tests::{file, no_env};
    use crate::tools::ToolRegistry;

    /// A task with no recorder: tests must not save into the real
    /// `~/.harness/sessions`, which would fill its history with test
    /// conversations, and must not need a HOME to run at all.
    fn test_task(id: u64, title: &str, files: FileTracker, agent: Agent, worktree: Option<Worktree>) -> Arc<Task> {
        Task::recording(id, title.into(), None, files, agent, Forks::default(), None, worktree)
    }

    #[tokio::test]
    async fn stream_progress_is_private_throttled_and_resets_each_attempt() {
        let (client, _) = crate::agent::mock::gateway(|_| (vec![], "end_turn", 1)).await;
        let agent = Agent::new(client, ToolRegistry::new(), "sys");
        let task = test_task(1, "test", FileTracker::default(), agent, None);
        let mut observer = WebObserver::new(&task);
        observer.on_request_start();
        observer.on_response_bytes(12);
        observer.on_thinking_delta("");
        observer.on_thinking_delta("Checking ");
        observer.on_response_bytes(21);
        observer.on_thinking_delta("the result");
        observer.on_tool_input_start("write");
        observer.on_tool_input_delta("private argument");
        observer.last_update -= Duration::from_secs(1);
        observer.on_response_bytes(100);
        observer.on_request_start();
        let (events, _) = task.subscribe(0);
        let thinking: Vec<_> = events.iter().filter(|e| e.thinking).map(|e| serde_json::from_str::<Value>(&e.data).unwrap()).collect();
        assert_eq!(json!(thinking), json!([
            {"type":"thinking", "text":"Checking "}, {"type":"thinking", "text":"the result"}
        ]));
        let stages: Vec<_> = events.iter().filter(|e| !e.thinking).map(|e| {
            let event: Value = serde_json::from_str(&e.data).unwrap();
            assert!(event.get("text").is_none());
            assert_eq!(event["type"], "request_progress");
            assert!(event["at"].as_u64().unwrap() > 0);
            json!([event["phase"], event["received_bytes"]])
        }).collect();
        assert_eq!(json!(stages), json!([
            ["waiting", 0], ["receiving", 12], ["thinking", 12],
            ["tool_input", 33], ["tool_input", 133], ["waiting", 0]
        ]));
    }

    #[tokio::test]
    async fn user_questions_validate_answers_replay_and_disappear_on_cancellation() {
        use crate::tools::question::{Request, Answer as UserAnswer};
        let (client, _requests) = crate::agent::mock::gateway(|_| (vec![], "end_turn", 1)).await;
        let agent = Agent::new(client, ToolRegistry::new(), "sys");
        let task = test_task(1, "test", FileTracker::default(), agent, None);
        let request: Request = serde_json::from_value(json!({"question": "choose", "options": [
            {"label": "a", "description": "first"}, {"label": "b", "description": "second"}
        ]})).unwrap();
        let asker = WebAsker(Arc::downgrade(&task));
        let mut pending = Box::pin(asker.question(&request, Some("child")));
        assert!(futures::poll!(pending.as_mut()).is_pending());
        let (events, _) = task.subscribe(0);
        assert!(events.iter().any(|e| e.data.contains("user_question") && e.data.contains("child")));
        assert_eq!(task.summary()["pending_questions"], json!(1));
        assert_eq!(task.summary()["pending_question_ids"], json!([1]));
        assert_eq!(task.summary()["event_seq"], json!(1));
        assert!(task.answer_question(1, UserAnswer::Selected { index: 8 }).is_err());
        assert!(task.user_questions.lock().unwrap().contains_key(&1));
        assert!(task.answer_question(1, UserAnswer::Selected { index: 1 }).unwrap());
        assert!(matches!(pending.await, Some(UserAnswer::Selected { index: 1 })));
        assert_eq!(task.summary()["pending_questions"], json!(0));
        assert_eq!(task.summary()["pending_question_ids"], json!([]));
        assert!(!task.answer_question(1, UserAnswer::Cancelled {}).unwrap());
        let mut pending = Box::pin(asker.question(&request, None));
        assert!(futures::poll!(pending.as_mut()).is_pending());
        drop(pending);
        assert!(task.user_questions.lock().unwrap().is_empty());
        let (events, _) = task.subscribe(0);
        assert_eq!(events.iter().filter(|e| e.data.contains("user_question_answered")).count(), 2);
    }

    #[tokio::test]
    async fn subagent_model_shows_in_summary_and_follows_choices() {
        let config = file(json!({"model": "mock/main", "subagent_model": "mock/fast", "providers": {
            "mock": {"protocol": "anthropic", "base_url": "http://127.0.0.1:1", "api_key": "test",
                     "models": {"main": {}, "fast": {}, "slow": {}}}
        }}));
        let client = Client::new(Providers::from_parts(&config, &no_env).unwrap()).unwrap();
        let agent = Agent::new(client, ToolRegistry::new(), "sys");
        let task = test_task(1, "test", FileTracker::default(), agent, None);
        // With no session override, the configured model shows in the summary.
        assert_eq!(task.summary()["subagent_model"], json!("mock/fast"));

        // A session override wins over the configured one.
        let mut agent = task.agent.lock().await;
        task.set_subagent_model(&mut agent, Some("mock/slow")).unwrap();
        drop(agent);
        assert_eq!(task.summary()["subagent_model"], json!("mock/slow"));

        // `None` follows the main model: no subagent model at all.
        let mut agent = task.agent.lock().await;
        task.set_subagent_model(&mut agent, None).unwrap();
        drop(agent);
        assert_eq!(task.summary()["subagent_model"], json!(null));
    }

    #[tokio::test]
    async fn context_usage_is_in_the_summary_and_streamed() {
        let (client, _requests) = crate::agent::mock::gateway(|_| {
            (vec![json!({"type": "text", "text": "ok"})], "end_turn", 1234)
        })
        .await;
        let agent = Agent::new(client, ToolRegistry::new(), "sys");
        let task = test_task(1, "test", FileTracker::default(), agent, None);
        assert_eq!(task.summary()["context"]["context_window_size"], json!(10_000));
        let (_, mut events) = task.subscribe(0);
        task.start_turn(vec![json!({"type": "text", "text": "hi"})], json!({"type": "user", "text": "hi"})).unwrap();
        let mut seen = Vec::new();
        while !seen.iter().any(|e: &String| e.contains(r#""type":"done""#) || e.contains(r#""type":"error""#)) {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
            seen.push(event.data.to_string());
        }
        let context = seen.iter().find(|e| e.contains(r#""type":"context""#)).expect("context event");
        assert!(context.contains(r#""used_tokens":1244"#), "{context}");
        assert!(context.contains(r#""context_window_size":10000"#), "{context}");
        assert!(context.contains(r#""used_percentage":12"#), "{context}");
        assert_eq!(
            task.summary()["context"],
            json!({"used_tokens": 1244, "context_window_size": 10_000, "used_percentage": 12})
        );
    }

    #[tokio::test]
    async fn summary_tracks_when_the_current_run_started_and_clears_it_when_idle() {
        let (client, _requests) = crate::agent::mock::gateway(|_| {
            (vec![json!({"type": "text", "text": "ok"})], "end_turn", 1)
        })
        .await;
        let agent = Agent::new(client, ToolRegistry::new(), "sys");
        let task = test_task(1, "test", FileTracker::default(), agent, None);
        assert_eq!(task.summary()["started"], json!(0));
        let (_, mut events) = task.subscribe(0);
        task.start_turn(vec![json!({"type": "text", "text": "hi"})], json!({"type": "user", "text": "hi"})).unwrap();
        let started = task.summary()["started"].as_u64().unwrap();
        assert!(started > 0);
        let backlog = task.subscribe(0).0;
        let status = backlog.iter().find(|e| e.data.contains(r#""type":"status""#)).expect("status event");
        let field = format!(r#""started":{started}"#);
        assert!(status.data.contains(field.as_str()), "{}", status.data);

        // Pretend the turn has been running for a while, so the finished
        // duration is measurable.
        let five_ago = unix_now().saturating_sub(5);
        task.meta.lock().unwrap().started = Some(five_ago);
        let mut seen = Vec::new();
        while !seen.iter().any(|e: &String| e.contains(r#""status":"idle""#)) {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
            seen.push(event.data.to_string());
        }
        let done = seen.iter().find(|e| e.contains(r#""type":"done""#)).expect("done event");
        let elapsed = task.summary()["elapsed"].as_u64().unwrap();
        assert!(elapsed >= 5, "{elapsed}");
        assert!(done.contains(&format!(r#""elapsed_seconds":{elapsed}"#)), "{done}");
        assert_eq!(task.summary()["started"], json!(0));
        assert!(seen.iter().any(|e| e.contains(r#""type":"status""#) && e.contains(r#""started":0"#)), "{seen:?}");
    }

    #[tokio::test]
    async fn a_report_for_an_idle_task_starts_a_turn() {
        // A gateway that refuses every request, so the turn ends at once.
        let app = axum::Router::new().route("/v1/messages", axum::routing::post(|| async { (axum::http::StatusCode::BAD_REQUEST, "no") }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = file(json!({"model": "mock/main", "providers": {
            "mock": {"protocol": "anthropic", "base_url": url, "api_key": "test"}
        }}));
        let client = Client::new(Providers::from_parts(&config, &no_env).unwrap()).unwrap();
        let agent = Agent::new(client, ToolRegistry::new(), "sys");
        let task = test_task(1, "test", FileTracker::default(), agent, None);
        let (_, mut events) = task.subscribe(0);
        task.inbox.push("<subagent-notification>…</subagent-notification>".into(), true);
        let mut seen = Vec::new();
        while !seen.iter().any(|e: &String| e.contains(r#""type":"error""#)) {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
            seen.push(event.data.to_string());
        }
        assert!(seen[0].contains(r#""type":"wake""#), "{seen:?}");
        let agent = task.agent.lock().await;
        assert!(agent.messages()[0].content[0]["text"].as_str().unwrap().contains("subagent-notification"), "the report is kept");
    }

    #[tokio::test]
    async fn a_task_in_a_worktree_runs_its_tools_there() {
        let repo = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(repo.path()).args(args).output().unwrap().status.success());
        run(&["init", "-q"]);
        run(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "start"]);
        let worktree = Worktree::create(repo.path(), &format!("task-{}", std::process::id())).unwrap();
        let dir = worktree.dir.clone();
        let branch = worktree.branch.clone();
        let (client, _requests) = crate::agent::mock::gateway(|n| match n {
            0 => (vec![json!({"type": "tool_use", "id": "w1", "name": "write", "input": {"path": "made.txt", "content": "x"}})], "tool_use", 10),
            _ => (vec![json!({"type": "text", "text": "done"})], "end_turn", 10),
        })
        .await;
        let agent = Agent::new(client, ToolRegistry::with_defaults(FileTracker::default()), "sys");
        let task = test_task(1, "test", FileTracker::default(), agent, Some(worktree));
        let (_, mut events) = task.subscribe(0);
        task.start_turn(vec![json!({"type": "text", "text": "go"})], json!({"type": "user", "text": "go"})).unwrap();
        let mut seen = Vec::new();
        while !seen.iter().any(|event: &String| event.contains(r#""type":"done""#) || event.contains(r#""type":"error""#)) {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
            seen.push(event.data.to_string());
        }
        assert!(dir.join("made.txt").exists(), "the write landed in the worktree");
        assert!(!repo.path().join("made.txt").exists(), "not in the main checkout");
        let summary = task.summary();
        assert_eq!(summary["worktree"]["dir"], json!(dir.display().to_string()));
        assert_eq!(summary["worktree"]["exists"], json!(true));
        assert!(!seen.iter().any(|event| event.contains(r#""type":"error""#)), "{seen:?}");
        let _ = std::process::Command::new("git").arg("-C").arg(repo.path()).args(["worktree", "remove", "--force", &dir.display().to_string()]).output();
        let _ = std::process::Command::new("git").arg("-C").arg(repo.path()).args(["branch", "-D", &branch]).output();
    }

    #[test]
    fn history_only_replays_visible_thinking_text() {
        let events = history_events(&[crate::llm::Message {
            role: "assistant",
            source: None,
            content: vec![
                json!({"type": "redacted_thinking", "data": "hidden"}),
                json!({"type": "thinking", "thinking": "", "signature": "sig"}),
                json!({"type": "thinking", "thinking": "Check", "signature": "sig"}),
                json!({"type": "openai_reasoning", "item": {"encrypted_content": "secret", "summary": [
                    {"type": "summary_text", "text": "One"}, {"type": "summary_text", "text": "Two"}
                ]}}),
                json!({"type": "text", "text": "Answer"}),
            ],
        }]);
        assert_eq!(
            json!(events),
            json!([
                {"type": "thinking", "text": "Check", "complete": true},
                {"type": "thinking", "text": "One\n\nTwo", "complete": true},
                {"type": "text", "text": "Answer"}, {"type": "text_end"}
            ])
        );
    }

    #[test]
    fn history_events_keep_user_images() {
        use crate::llm::Message;
        let source = json!({"type": "base64", "media_type": "image/png", "data": "aGk="});
        let messages = vec![
            Message::user(vec![
                json!({"type": "text", "text": "[Image #1]:"}),
                json!({"type": "image", "source": source}),
                json!({"type": "text", "text": "look [Image #1]"}),
            ]),
            Message::user(vec![json!({"type": "tool_result", "tool_use_id": "t1", "content": "ok"})]),
        ];
        let events = history_events(&messages);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["text"], json!("look [Image #1]"));
        assert_eq!(events[0]["images"], json!([{"type": "image", "source": source, "title": null}]));
    }
}
