//! Managed sessions: one task's main agent driving other tasks in the same
//! workspace with the session_* tools, plus the project-level overview.
//!
//! Every tool here acts on the shared task table. A coordinator task can
//! create, list, message, wait on, read and stop any other task, which is what
//! makes "one conversation manages other conversations" possible without the
//! user opening a window per task.

use super::*;
use std::sync::Weak;

/// The task the session tools belong to, so a coordinator can derive its
/// project from itself before any task id is passed in.
#[derive(Default)]
pub struct Scope {
    task: Mutex<Option<Weak<Task>>>,
}

impl Scope {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn set(&self, task: Weak<Task>) {
        *self.task.lock().unwrap() = Some(task);
    }

    pub fn current(&self) -> Option<Arc<Task>> {
        self.task.lock().unwrap().as_ref().and_then(Weak::upgrade)
    }
}

/// The model-facing tools a coordinator (main agent, not a subagent type) gets.
#[allow(dead_code)]
pub const TOOLS: [&str; 6] = [
    "session_create",
    "session_list",
    "session_send",
    "session_wait",
    "session_read",
    "session_stop",
];

/// Registers the session tools in a task's tool registry.
pub fn register(tools: &mut ToolRegistry, state: &Shared, scope: &Arc<Scope>) {
    tools.register(SessionCreate(state.clone(), scope.clone()));
    tools.register(SessionList(state.clone(), scope.clone()));
    tools.register(SessionSend(state.clone(), scope.clone()));
    tools.register(SessionWait(state.clone(), scope.clone()));
    tools.register(SessionRead(state.clone(), scope.clone()));
    tools.register(SessionStop(state.clone(), scope.clone()));
}

fn output(text: String) -> crate::tools::ToolOutput {
    crate::tools::ToolOutput::ok(text)
}

fn task_by_session(state: &Shared, scope: &Scope, id: &str) -> Result<Arc<Task>, String> {
    let project = scope
        .current()
        .ok_or("no active conversation")?
        .project_id();
    let tasks = state.tasks.lock().unwrap();
    tasks
        .values()
        .find(|t| t.session_id().as_deref() == Some(id) && t.project_id() == project)
        .cloned()
        .ok_or_else(|| format!("no task with session {id}"))
}

fn task_ref(task: &Task) -> Value {
    json!({
        "session_id": task.session_id(),
        "task_id": task.id,
        "title": task.title(),
        "status": task.status_str(),
        "active": task.is_active(),
        "project_id": task.project_id(),
        "orchestrator": task.orchestrator,
        "last_text": task.last_text(),
    })
}

struct SessionCreate(Shared, Arc<Scope>);

#[async_trait::async_trait]
impl crate::tools::Tool for SessionCreate {
    fn name(&self) -> &str {
        "session_create"
    }

    fn description(&self) -> &str {
        "Start another conversation (task) in this workspace with its own agent and return its session_id \
         at once; the new session inherits this conversation's project and runs in parallel. Do not wait for \
         it: when its turn finishes, a <session-notification> report with its reply arrives in your inbox \
         and starts a turn for you when you are idle. End your turn after dispatch. Use session_read for a requested update, \
         and session_list to see what is running."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "The complete, self-contained task for the new session."},
                "title": {"type": "string", "description": "Optional short title for the sidebar."},
                "model": {"type": "string", "description": "Optional model spec for the new session."},
                "effort": {"type": "string", "description": "Optional reasoning effort, e.g. high."}
            },
            "required": ["prompt"]
        })
    }

    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        crate::tools::scheduling::Access::Concurrent
    }

    async fn run(&self, input: Value) -> crate::tools::ToolOutput {
        let result = self.run_inner(input).await;
        match result {
            Ok(value) => output(value.to_string()),
            Err(error) => crate::tools::ToolOutput::error(error),
        }
    }
}

impl SessionCreate {
    async fn run_inner(&self, input: Value) -> Result<Value, String> {
        let prompt = input["prompt"].as_str().map(str::trim).unwrap_or("");
        if prompt.is_empty() {
            return Err("prompt is empty".into());
        }
        let project_id = self.1.current().and_then(|task| task.project_id());
        // Reuse the dashboard's own creation path so sessions behave exactly
        // like ones the user starts.
        let new = NewTask {
            prompt: prompt.to_string(),
            agent: Some("main".to_string()),
            model: input["model"].as_str().map(str::to_string),
            effort: input["effort"].as_str().map(str::to_string),
            subagent_model: None,
            images: Vec::new(),
            title: input["title"].as_str().map(str::to_string),
            worktree: false,
            isolation: None,
            tool_mode: None,
            browser_mode: None,
            project_id,
            orchestrator: false,
            parent: self.1.current().map(|task| Arc::downgrade(&task)),
        };
        let created = super::create_task(State(self.0.clone()), Json(new))
            .await
            .map_err(|(_, body)| {
                body["error"]
                    .as_str()
                    .unwrap_or("could not create the session")
                    .to_string()
            })?;
        let id = created.0["session_id"].as_str().unwrap_or("").to_string();
        let task_id = created.0["id"].as_u64().unwrap_or(0);
        // Never wait here: the session runs in parallel and reports back to
        // this session's inbox when its turn finishes.
        Ok(json!({
            "session_id": id,
            "task_id": task_id,
            "status": "running",
            "background": true,
            "next": "Do not wait or poll. Finish your turn. The result will arrive automatically.",
        }))
    }
}

struct SessionList(Shared, Arc<Scope>);

#[async_trait::async_trait]
impl crate::tools::Tool for SessionList {
    fn name(&self) -> &str {
        "session_list"
    }

    fn description(&self) -> &str {
        "List the conversations (tasks) in this workspace with their status, project and latest reply. \
         Use it to see what is running, waiting for you, or finished, before messaging or stopping one."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "project_id": {"type": "string", "description": "Only sessions in this project, when set."},
            "running_only": {"type": "boolean", "description": "Only active sessions."}
        }})
    }

    fn read_only(&self) -> bool {
        true
    }

    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        crate::tools::scheduling::Access::Concurrent
    }

    async fn run(&self, input: Value) -> crate::tools::ToolOutput {
        let project = input["project_id"].as_str();
        let running_only = input["running_only"].as_bool().unwrap_or(false);
        let tasks: Vec<Arc<Task>> = self.0.tasks.lock().unwrap().values().cloned().collect();
        let Some(current) = self.1.current() else {
            return output("[]".into());
        };
        let bound = current.project_id();
        let rows: Vec<Value> = tasks
            .into_iter()
            .filter(|t| t.project_id() == bound)
            .filter(|t| project.is_none_or(|p| t.project_id().as_deref() == Some(p)))
            .filter(|t| !running_only || t.is_active())
            .map(|t| task_ref(&t))
            .collect();
        output(Value::Array(rows).to_string())
    }
}

struct SessionSend(Shared, Arc<Scope>);

#[async_trait::async_trait]
impl crate::tools::Tool for SessionSend {
    fn name(&self) -> &str {
        "session_send"
    }

    fn description(&self) -> &str {
        "Send a message to another session (task): steers it while it runs, or starts a new turn when it \
         is idle. Use session_list to find the session_id."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "session_id": {"type": "string", "description": "The session to message."},
            "prompt": {"type": "string", "description": "The message."}
        }, "required": ["session_id", "prompt"]})
    }

    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        crate::tools::scheduling::Access::Concurrent
    }

    async fn run(&self, input: Value) -> crate::tools::ToolOutput {
        let Some(session) = input["session_id"].as_str() else {
            return crate::tools::ToolOutput::error("session_id is required");
        };
        let prompt = input["prompt"].as_str().unwrap_or("").trim();
        if prompt.is_empty() {
            return crate::tools::ToolOutput::error("prompt is empty");
        }
        let task = match task_by_session(&self.0, &self.1, session) {
            Ok(task) => task,
            Err(e) => return crate::tools::ToolOutput::error(e),
        };
        let client = match self.0.live.read().unwrap().client() {
            Ok(client) => task.current_client(client),
            Err(e) => {
                return crate::tools::ToolOutput::error(
                    e.1["error"].as_str().unwrap_or("").to_string(),
                );
            }
        };
        let message = super::user_message(
            &self.0,
            prompt,
            crate::session::now(),
            &task.session_scope,
            &task.files,
            &[],
            &client,
            task.def.as_ref(),
            task.tool_mode,
        )
        .await;
        let (work, event) = match message {
            Ok(message) => message,
            Err((_, body)) => {
                return crate::tools::ToolOutput::error(
                    body["error"]
                        .as_str()
                        .unwrap_or("could not prepare the message")
                        .to_string(),
                );
            }
        };
        match task.send(work, event) {
            Ok(()) => {
                let summary = task.summary();
                output(
                    json!({"ok": true, "session_id": session, "status": summary["status"]})
                        .to_string(),
                )
            }
            Err(e) => crate::tools::ToolOutput::error(e.to_string()),
        }
    }
}

struct SessionWait(Shared, Arc<Scope>);

/// A finished child's report is collected when its creator reads a snapshot of
/// it, so remove the pending completion report; another session querying must
/// not consume the creator's notification, and a running child's report is not
/// out yet.
fn acknowledge_child_completion(scope: &Scope, child: &Task, active: bool) {
    if !active
        && let Some(caller) = scope.current()
        && child
            .parent()
            .is_some_and(|parent| Arc::ptr_eq(&parent, &caller))
    {
        caller.acknowledge_completion(&child.completion_key());
    }
}

#[async_trait::async_trait]
impl crate::tools::Tool for SessionWait {
    fn name(&self) -> &str {
        "session_wait"
    }

    fn description(&self) -> &str {
        "Return a status snapshot immediately. Never blocks, even with timeout_ms. \
         Do not poll. The creator receives a completion notification automatically."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "session_id": {"type": "string", "description": "The session to check."},
            "timeout_ms": {"type": "number", "description": "Legacy parameter, ignored."}
        }, "required": ["session_id"]})
    }

    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        crate::tools::scheduling::Access::Concurrent
    }

    async fn run(&self, input: Value) -> crate::tools::ToolOutput {
        let Some(session) = input["session_id"].as_str() else {
            return crate::tools::ToolOutput::error("session_id is required");
        };
        let task = match task_by_session(&self.0, &self.1, session) {
            Ok(task) => task,
            Err(e) => return crate::tools::ToolOutput::error(e),
        };
        // A query must never hold up the next user turn. Only the creator
        // consuming its own finished child acknowledges the completion report;
        // a third session querying never consumes the creator's notification.
        let mut snapshot = task_ref(&task);
        snapshot["timed_out"] = json!(false);
        if snapshot["active"] == true {
            snapshot["next"] =
                json!("Still running. Do not poll. End this turn unless there is other work.");
        }
        acknowledge_child_completion(&self.1, &task, snapshot["active"] == true);
        output(snapshot.to_string())
    }
}

/// Bytes of text one `session_read(full)` result may carry in all. A
/// session's raw history can include screenshots, documents and nested tool
/// logs megabytes large; the reader gets the shape of the work, not the payload.
const SESSION_READ_LIMIT: usize = 24 * 1024;
/// Bytes one text block, tool result or tool input may show.
const SESSION_READ_BLOCK: usize = 2 * 1024;

/// The last messages of a session as a compact transcript: no images,
/// documents or reasoning, and bounded text.
fn read_excerpt(messages: &[crate::llm::Message]) -> Vec<Value> {
    let mut left = SESSION_READ_LIMIT;
    messages
        .iter()
        .map(|message| {
            let mut content = Vec::new();
            for block in &message.content {
                match block["type"].as_str().unwrap_or("") {
                    "text" => {
                        if let Some(text) = block["text"].as_str() {
                            content.push(json!({
                                "type": "text",
                                "text": excerpt_text(text, &mut left),
                            }));
                        }
                    }
                    "image" => content.push(json!({"type": "text", "text": "[image omitted]"})),
                    "document" => {
                        let title = block["title"].as_str().unwrap_or("document");
                        content.push(json!({"type": "text", "text": format!("[{title} omitted]")}));
                    }
                    "tool_use" => {
                        let input = json!(block["input"]).to_string();
                        content.push(json!({
                            "type": "tool_use",
                            "name": block["name"],
                            "input": excerpt_text(&input, &mut left),
                        }));
                    }
                    "tool_result" => {
                        let text = tool_result_excerpt(&block["content"]);
                        content.push(json!({
                            "type": "tool_result",
                            "tool_use_id": block["tool_use_id"],
                            "content": excerpt_text(&text, &mut left),
                            "is_error": block["is_error"] == true,
                        }));
                    }
                    _ => {}
                }
            }
            json!({"role": message.role, "content": content})
        })
        .collect()
}

fn tool_result_excerpt(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str() {
                Some("text") => block["text"].as_str().map(str::to_string),
                Some("image") => Some("[image omitted]".into()),
                Some("document") => Some("[document omitted]".into()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn excerpt_text(text: &str, left: &mut usize) -> String {
    if *left == 0 {
        return "[omitted]".into();
    }
    let cut = crate::tools::truncate(text, (*left).min(SESSION_READ_BLOCK));
    *left = (*left).saturating_sub(cut.len());
    cut
}

struct SessionRead(Shared, Arc<Scope>);

#[async_trait::async_trait]
impl crate::tools::Tool for SessionRead {
    fn name(&self) -> &str {
        "session_read"
    }

    fn description(&self) -> &str {
        "Read a session's latest reply (or a compact transcript of the last 20 messages when full is true; \
         images, reasoning and oversized tool results are trimmed). Use it to collect the results of a session \
         you started in the background."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "session_id": {"type": "string", "description": "The session to read."},
            "full": {"type": "boolean", "description": "Include the last 20 messages, not only the latest reply."}
        }, "required": ["session_id"]})
    }

    fn read_only(&self) -> bool {
        true
    }

    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        crate::tools::scheduling::Access::Concurrent
    }

    async fn run(&self, input: Value) -> crate::tools::ToolOutput {
        let Some(session) = input["session_id"].as_str() else {
            return crate::tools::ToolOutput::error("session_id is required");
        };
        let task = match task_by_session(&self.0, &self.1, session) {
            Ok(task) => task,
            Err(e) => return crate::tools::ToolOutput::error(e),
        };
        if !input["full"].as_bool().unwrap_or(false) {
            return output(
                json!({
                    "session_id": session,
                    "status": task.status_str(),
                    "last_text": task.last_text(),
                })
                .to_string(),
            );
        }
        let Some(mut agent) = task.agent.try_lock().ok() else {
            return output(
                json!({
                    "session_id": session,
                    "status": task.status_str(),
                    "last_text": task.last_text(),
                })
                .to_string(),
            );
        };
        task.ensure_loaded(&mut agent);
        let history = agent.conversation();
        let start = history.len().saturating_sub(20);
        let messages = read_excerpt(&history[start..]);
        output(
            json!({"session_id": session, "status": task.status_str(), "messages": messages})
                .to_string(),
        )
    }
}

struct SessionStop(Shared, Arc<Scope>);

#[async_trait::async_trait]
impl crate::tools::Tool for SessionStop {
    fn name(&self) -> &str {
        "session_stop"
    }

    fn description(&self) -> &str {
        "Stop a session's running turn (cancels it; the saved conversation stays)."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "session_id": {"type": "string", "description": "The session to stop."}
        }, "required": ["session_id"]})
    }

    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        crate::tools::scheduling::Access::Concurrent
    }

    async fn run(&self, input: Value) -> crate::tools::ToolOutput {
        let Some(session) = input["session_id"].as_str() else {
            return crate::tools::ToolOutput::error("session_id is required");
        };
        let task = match task_by_session(&self.0, &self.1, session) {
            Ok(task) => task,
            Err(e) => return crate::tools::ToolOutput::error(e),
        };
        if !task.cancel() {
            return output(json!({"stopped": false, "session_id": session}).to_string());
        }
        task.save_cancelled().await;
        output(json!({"stopped": true, "session_id": session}).to_string())
    }
}

/// How the project overview reads a task: what the user still has to do.
fn waiting_on_user(summary: &Value) -> bool {
    summary["pending_permissions"].as_u64().unwrap_or(0) > 0
        || summary["pending_questions"].as_u64().unwrap_or(0) > 0
}

#[derive(Deserialize)]
pub(super) struct OverviewQuery {
    // The project pane already has saved sessions. Avoid scanning every
    // workspace's history or returning unrelated transcripts on each poll.
    live_project: Option<String>,
}

/// A project's sessions and what state each one is in, for the desktop's
/// project overview. Tasks belong to one workspace process; stored sessions
/// from other workspaces are included as idle history.
pub(super) async fn overview(
    State(state): State<Shared>,
    Query(query): Query<OverviewQuery>,
) -> ApiResult<Json<Value>> {
    let live: Vec<Arc<Task>> = state.tasks.lock().unwrap().values().cloned().collect();
    let mut sessions: Vec<Value> = Vec::new();
    let mut seen: BTreeMap<String, Value> = BTreeMap::new();
    for task in &live {
        let Some(id) = task.session_id() else {
            continue;
        };
        let project = task.project_id();
        if query.live_project.is_some() && query.live_project != project {
            continue;
        }
        let summary = task.summary();
        let last_text = task.last_text();
        let item = json!({
            "id": id,
            "title": task.title(),
            "project_id": project,
            "orchestrator": task.orchestrator,
            "task": task.id,
            "status": summary["status"],
            "waiting_on_user": waiting_on_user(&summary),
            "questions": task.pending_questions(),
            "last_text": if query.live_project.is_some() { last_text.chars().take(160).collect::<String>() } else { last_text },
            "updated": summary["started"],
        });
        seen.insert(id.clone(), item.clone());
        sessions.push(item);
    }
    if query.live_project.is_none()
        && let Some(store) = state.store.clone()
    {
        for m in store
            .list_all()
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        {
            if seen.contains_key(&m.id) {
                continue;
            }
            sessions.push(json!({
                "id": m.id,
                "title": m.title,
                "project_id": m.project_id,
                "orchestrator": m.orchestrator,
                "questions": [],
                "task": null,
                "status": "idle",
                "waiting_on_user": false,
                "last_text": "",
                "updated": m.updated,
            }));
        }
    }
    Ok(Json(Value::Array(group_overview(sessions))))
}

// ---------------------------------------------------------------------------
// Trajectory API

/// Privacy reminder included in trajectory responses and exports. Trajectory
/// events are the raw observed stream, not a redacted summary.
const TRAJECTORY_NOTICE: &str = "Trajectory data contains full tool inputs/outputs and model reasoning (thinking). Treat exports as sensitive and keep them local unless you intend to share them.";

/// Query for the trajectory view. `format=jsonl` returns the export body
/// instead of the JSON document.
#[derive(Deserialize, Default)]
pub(super) struct TrajectoryQuery {
    pub(super) format: Option<String>,
}

/// Session ids are generated as ASCII time/random ids and may be used as a
/// unique prefix. Refuse anything that could escape a storage path when the
/// decoded path segment reaches a file backend.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn parse_trajectory_format(format: Option<&str>) -> ApiResult<bool> {
    match format.map(str::trim) {
        None | Some("") => Ok(false),
        Some(value) if value.eq_ignore_ascii_case("json") => Ok(false),
        Some(value)
            if value.eq_ignore_ascii_case("jsonl") || value.eq_ignore_ascii_case("ndjson") =>
        {
            Ok(true)
        }
        Some(other) => Err(bad_request(format!(
            "unsupported trajectory format `{other}`; use jsonl or omit"
        ))),
    }
}

#[derive(Debug)]
struct TrajectoryData {
    session: Value,
    source: &'static str,
    events: Vec<Value>,
    usage: Vec<Value>,
    subagents: Vec<Value>,
}

impl TrajectoryData {
    fn document(&self) -> Value {
        json!({
            "session": self.session,
            "source": self.source,
            "count": self.events.len(),
            "events": self.events,
            "usage": self.usage,
            "subagents": self.subagents,
            "notice": TRAJECTORY_NOTICE,
        })
    }

    fn export_header(&self) -> Value {
        json!({
            "type": "header",
            "version": 1,
            "exported_at": crate::session::now(),
            "session_id": self.session["id"],
            "title": self.session["title"],
            "project_id": self.session["project_id"],
            "model": self.session["model"],
            "created": self.session["created"],
            "updated": self.session["updated"],
            "messages": self.session["messages"],
            "elapsed": self.session["elapsed"],
            "task": self.session["task"],
            "status": self.session["status"],
            "live": self.session["live"],
            "source": self.source,
            "event_count": self.events.len(),
            "usage": self.usage,
            "subagents": self.subagents,
            "notice": TRAJECTORY_NOTICE,
        })
    }

    /// Header line followed by one JSON event per line, newline terminated.
    fn jsonl(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.export_header().to_string());
        out.push('\n');
        for event in &self.events {
            out.push_str(&event.to_string());
            out.push('\n');
        }
        out
    }
}

/// The session block shared by live and saved trajectory views.
fn trajectory_session(meta: Option<&crate::session::Meta>, task: Option<&Arc<Task>>) -> Value {
    let mut session = match (meta, task) {
        (Some(meta), task) => session_json(meta, task.map(|t| t.id)),
        (None, Some(task)) => {
            let summary = task.summary();
            json!({
                "id": summary["session_id"],
                "title": summary["title"],
                "model": summary["model"],
                "messages": 0,
                "created": summary["created"],
                "updated": summary["started"],
                "elapsed": summary["elapsed"],
                "cwd": "",
                "task": task.id,
                "archived": false,
                "browser_mode": summary["browser_mode"],
                "project_id": summary["project_id"],
                "orchestrator": summary["orchestrator"],
                "interrupted": summary["interrupted"],
            })
        }
        (None, None) => Value::Null,
    };
    match task {
        Some(task) => {
            let summary = task.summary();
            session["live"] = json!(true);
            session["status"] = summary["status"].clone();
            session["title"] = summary["title"].clone();
            session["model"] = summary["model"].clone();
            session["project_id"] = summary["project_id"].clone();
            session["elapsed"] = summary["elapsed"].clone();
            session["task"] = json!(task.id);
            session["context"] = summary["context"].clone();
            session["interrupted"] = summary["interrupted"].clone();
        }
        None => {
            session["live"] = json!(false);
            session["status"] = json!("saved");
            session["task"] = Value::Null;
        }
    }
    session
}

/// Token totals for a live task. A running turn holds the agent lock, so an
/// unavailable lock just leaves usage out of this read; the next request
/// (or the finish) reports it.
fn task_usage(task: &Task) -> Vec<Value> {
    let Ok(agent) = task.agent.try_lock() else {
        return Vec::new();
    };
    agent
        .usage()
        .models()
        .into_iter()
        .map(|(model, totals)| {
            json!({
                "model": model,
                "requests": totals.requests,
                "input_tokens": totals.usage.input_tokens,
                "cache_read_tokens": totals.usage.cache_read_tokens,
                "cache_write_tokens": totals.usage.cache_write_tokens,
                "output_tokens": totals.usage.output_tokens,
            })
        })
        .collect()
}

/// Adds the normalized fields a trajectory consumer needs while preserving
/// every raw event field for detail views and export.
fn decorate_trajectory_events(events: Vec<Value>) -> Vec<Value> {
    events
        .into_iter()
        .enumerate()
        .map(|(index, mut event)| {
            if !event.is_object() {
                event = json!({"type": "raw", "value": event});
            }
            event["index"] = json!(index);
            if event.get("type").and_then(Value::as_str).is_none() {
                event["type"] = json!("event");
            }
            if event.get("at").is_none()
                && let Some(at) = event
                    .get("time")
                    .or_else(|| event.get("timestamp"))
                    .cloned()
                    .filter(|v| v.is_u64())
            {
                event["at"] = at;
            }
            if event.get("duration_ms").is_none()
                && let Some(seconds) = event.get("elapsed_seconds").and_then(Value::as_f64)
            {
                event["duration_ms"] = json!((seconds * 1000.0).round() as u64);
            }
            event
        })
        .collect()
}

/// Minimal trajectory built from saved conversation messages when no
/// observed trajectory sidecar/table exists yet (older sessions, or a
/// session whose trajectory has not been written).
fn fallback_trajectory_events(messages: &[crate::llm::Message]) -> Vec<Value> {
    let names: std::collections::HashMap<&str, &str> = messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter(|block| block["type"] == "tool_use")
        .filter_map(|block| Some((block["id"].as_str()?, block["name"].as_str()?)))
        .collect();
    let mut events = Vec::new();
    for message in messages {
        for block in &message.content {
            let mut event = match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or_default();
                    if text.is_empty() {
                        continue;
                    }
                    let kind = if message.role == "user" {
                        "user"
                    } else {
                        "text"
                    };
                    json!({"type": kind, "text": text})
                }
                Some("thinking") | Some("openai_reasoning") => {
                    let text = crate::llm::reasoning_text(block);
                    if text.trim().is_empty() {
                        continue;
                    }
                    json!({"type": "thinking", "text": text})
                }
                Some("tool_use") => {
                    let mut event = json!({
                        "type": "tool_call",
                        "name": block["name"].as_str().unwrap_or_default(),
                        "input": block["input"],
                    });
                    if let Some(id) = block["id"].as_str().filter(|id| !id.is_empty()) {
                        event["id"] = json!(id);
                    }
                    event
                }
                Some("tool_result") => {
                    let tool_use_id = block["tool_use_id"].as_str().unwrap_or_default();
                    let mut event = json!({
                        "type": "tool_result",
                        "name": names.get(tool_use_id).copied().unwrap_or_default(),
                        "content": crate::tools::result_text(&block["content"]),
                        "is_error": block["is_error"] == true,
                    });
                    if !tool_use_id.is_empty() {
                        event["id"] = json!(tool_use_id);
                    }
                    event
                }
                _ => continue,
            };
            if let Some(at) = message.at {
                event["at"] = json!(at);
            }
            events.push(event);
        }
    }
    events
}

fn load_trajectory_data(state: &AppState, id: &str) -> ApiResult<TrajectoryData> {
    if !valid_session_id(id) {
        return Err(bad_request("invalid session id"));
    }
    if state.store.is_none() && find_live_session(state, id).is_none() {
        return Err(bad_request("no home directory to find saved sessions in"));
    }
    // Live polling needs the header and observed events only. Loading the
    // entire transcript here decodes every attachment on each refresh.
    if let Some(task) = find_live_session(state, id) {
        let raw = task
            .trajectory_events()
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        if !raw.is_empty() {
            return Ok(TrajectoryData {
                session: trajectory_session(task.trajectory_meta().as_ref(), Some(&task)),
                source: "trajectory",
                events: decorate_trajectory_events(raw),
                usage: task_usage(&task),
                subagents: task.subagents.export(),
            });
        }
    }
    let saved = match state.store.clone() {
        Some(store) => match store.load(id) {
            Ok((meta, messages)) => Some((store, meta, messages)),
            Err(e) if find_live_session(state, id).is_none() => {
                return Err(api_error(StatusCode::NOT_FOUND, format!("{e:#}")));
            }
            Err(_) => None,
        },
        None => None,
    };
    // `store.load` accepts a unique id prefix; resolve it before looking for a
    // live task so a prefix opens the running task's live trajectory too.
    let live_id = saved
        .as_ref()
        .map(|(_, meta, _)| meta.id.as_str())
        .unwrap_or(id);
    let live = find_live_session(state, live_id);

    if let Some(task) = &live {
        let raw = task
            .trajectory_events()
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        let (source, raw) = if raw.is_empty() {
            match &saved {
                Some((store, meta, messages)) => {
                    let saved_raw = store.load_trajectory(&meta.id).map_err(|e| {
                        api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
                    })?;
                    if saved_raw.is_empty() {
                        ("messages", fallback_trajectory_events(messages))
                    } else {
                        ("trajectory", saved_raw)
                    }
                }
                None => ("messages", Vec::new()),
            }
        } else {
            ("trajectory", raw)
        };
        return Ok(TrajectoryData {
            session: trajectory_session(saved.as_ref().map(|(_, meta, _)| meta), Some(task)),
            source,
            events: decorate_trajectory_events(raw),
            usage: task_usage(task),
            subagents: task.subagents.export(),
        });
    }

    let Some((store, meta, messages)) = saved else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            format!("no saved session `{id}`"),
        ));
    };
    let raw = store
        .load_trajectory(&meta.id)
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let (source, raw) = if raw.is_empty() {
        ("messages", fallback_trajectory_events(&messages))
    } else {
        ("trajectory", raw)
    };
    let subagents = store
        .load_subagents(&meta.id)
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(TrajectoryData {
        session: trajectory_session(Some(&meta), None),
        source,
        events: decorate_trajectory_events(raw),
        usage: Vec::new(),
        subagents,
    })
}

fn export_filename(session: &str) -> String {
    let name: String = session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let name = if name.is_empty() {
        "session".into()
    } else {
        name
    };
    format!("{name}.trajectory.jsonl")
}

fn jsonl_response(data: &TrajectoryData) -> Response {
    let body = data.jsonl();
    let filename = export_filename(data.session["id"].as_str().unwrap_or("session"));
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    response
}

/// `GET /api/sessions/{id}/trajectory`: trajectory events for a saved or
/// live session. `?format=jsonl` returns the downloadable JSONL export.
pub(super) async fn trajectory(
    State(state): State<Shared>,
    Path(id): Path<String>,
    Query(query): Query<TrajectoryQuery>,
) -> ApiResult<Response> {
    let jsonl = parse_trajectory_format(query.format.as_deref())?;
    let data = load_trajectory_data(&state, &id)?;
    if jsonl {
        return Ok(jsonl_response(&data));
    }
    Ok(Json(data.document()).into_response())
}

/// `GET /api/sessions/{id}/trajectory/export`: the trajectory as an
/// attachment of JSONL: one header line followed by one event per line.
pub(super) async fn trajectory_export(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let data = load_trajectory_data(&state, &id)?;
    Ok(jsonl_response(&data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Agent;
    use crate::llm::{Client, Providers};
    use crate::security::permissions::{Answer, Request};
    use crate::session::Store;
    use crate::settings::Settings;

    /// A recorded task (so it has a session id and can carry a project) with
    /// a client that never sends a request.
    fn test_task(id: u64, title: &str, project: Option<&str>) -> (Arc<Task>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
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
            id,
            title.to_string(),
            None,
            FileTracker::default(),
            agent,
            Forks::default(),
            None,
            None,
            Some(store),
            BrowserMode::Auto,
            None,
            false,
            Scope::new(),
        );
        task.set_project_id(project.map(str::to_string));
        (task, dir)
    }

    #[test]
    fn renaming_a_live_task_updates_task_summary_and_session_store() {
        let (task, dir) = test_task(9, "old title", None);
        let session = task.session_id().expect("a recorded task has a session");
        task.set_title("新标题");
        assert_eq!(task.title(), "新标题");
        assert_eq!(task.summary()["title"], "新标题");
        assert_eq!(task_ref(&task)["title"], "新标题");
        let _ = (session, dir);
    }

    fn overview_item(
        id: &str,
        project: Option<&str>,
        task: Option<u64>,
        status: &str,
        waiting: bool,
    ) -> Value {
        json!({
            "id": id,
            "title": format!("title {id}"),
            "project_id": project,
            "task": task,
            "status": status,
            "waiting_on_user": waiting,
            "last_text": "",
            "updated": 0,
        })
    }

    #[test]
    fn task_ref_reports_session_status_and_project() {
        let (task, _dir) = test_task(7, "investigate", Some("proj-1"));
        let session = task.session_id().expect("a recorded task has a session");
        let row = task_ref(&task);
        assert_eq!(row["session_id"], session);
        assert_eq!(row["task_id"], 7);
        assert_eq!(row["title"], "investigate");
        assert_eq!(row["status"], "idle");
        assert_eq!(row["active"], false);
        assert_eq!(row["project_id"], "proj-1");
        assert_eq!(row["last_text"], "");

        let (unassigned, _dir) = test_task(8, "loose", None);
        assert_eq!(task_ref(&unassigned)["project_id"], Value::Null);
    }

    #[tokio::test]
    async fn session_wait_acknowledges_only_creators_own_finished_child() {
        let (creator, _creator_dir) = test_task(21, "creator", Some("p"));
        let (third, _third_dir) = test_task(22, "third", Some("p"));
        let (child, _child_dir) = test_task(23, "child", Some("p"));
        child.set_parent(Arc::downgrade(&creator));
        let creator_scope = Scope::new();
        creator_scope.set(Arc::downgrade(&creator));
        let third_scope = Scope::new();
        third_scope.set(Arc::downgrade(&third));

        let inbox = { creator.agent.lock().await.inbox().clone() };
        inbox.push_completion(child.completion_key(), "done".into());
        assert!(inbox.wants_turn());

        acknowledge_child_completion(&third_scope, &child, false);
        assert!(
            inbox.wants_turn(),
            "a third session must not consume the creator's report"
        );
        acknowledge_child_completion(&creator_scope, &child, true);
        assert!(
            inbox.wants_turn(),
            "a running child's report is not out yet"
        );
        acknowledge_child_completion(&creator_scope, &child, false);
        assert!(
            !inbox.wants_turn(),
            "the creator collects and acknowledges its own child"
        );
        assert!(inbox.take().is_empty());
    }

    #[tokio::test]
    async fn waiting_on_user_follows_pending_permissions_and_questions() {
        let (task, _dir) = test_task(1, "needs input", Some("p1"));
        assert!(!waiting_on_user(&task.summary()));

        let asker = task.permissions.asker().expect("tasks have a web asker");
        let asking = asker.clone();
        let permission = tokio::spawn(async move {
            asking
                .ask(&Request {
                    tool: "bash".into(),
                    input: json!({"command": "ls"}),
                    reason: "needs approval".into(),
                    suggestions: Vec::new(),
                    agent: None,
                })
                .await
        });
        wait_until(&task, "pending_permissions", 1).await;
        assert!(waiting_on_user(&task.summary()));
        let id = task.summary()["pending_permission_ids"][0]
            .as_u64()
            .unwrap();
        assert!(task.answer(id, Answer::Allow));
        assert_eq!(permission.await.unwrap(), Some(Answer::Allow));
        assert!(!waiting_on_user(&task.summary()));

        let questioning = asker.clone();
        let question = tokio::spawn(async move {
            questioning
                .question(
                    &crate::tools::question::Request {
                        question: "Which?".into(),
                        options: Vec::new(),
                    },
                    None,
                )
                .await
        });
        wait_until(&task, "pending_questions", 1).await;
        assert!(waiting_on_user(&task.summary()));
        let id = task.summary()["pending_question_ids"][0].as_u64().unwrap();
        assert_eq!(
            task.answer_question(
                id,
                crate::tools::question::Answer::Custom {
                    text: "this one".into()
                }
            ),
            Ok(true)
        );
        let answer = question.await.unwrap().expect("the question was answered");
        assert!(matches!(
            answer,
            crate::tools::question::Answer::Custom { text } if text == "this one"
        ));
        assert!(!waiting_on_user(&task.summary()));
    }

    async fn wait_until(task: &Task, key: &str, expected: u64) {
        for _ in 0..1000 {
            if task.summary()[key].as_u64() == Some(expected) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        panic!("timed out waiting for {key} == {expected}");
    }

    #[test]
    fn group_overview_groups_by_project_active_tasks_first() {
        let items = vec![
            overview_item("saved-p1", Some("p1"), None, "idle", false),
            overview_item("live-p1-idle", Some("p1"), Some(1), "idle", false),
            overview_item("live-p1-run", Some("p1"), Some(2), "running", false),
            overview_item("live-p1-wait", Some("p1"), Some(3), "waiting", true),
            overview_item("live-p2", Some("p2"), Some(4), "running", true),
            overview_item("saved-none", None, None, "idle", false),
        ];
        let groups = group_overview(items);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0]["project_id"], Value::Null);
        assert_eq!(groups[1]["project_id"], "p1");
        assert_eq!(groups[2]["project_id"], "p2");

        let p1 = &groups[1];
        let sessions = p1["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 4);
        // Live tasks come before saved sessions, keeping their relative order.
        assert!(sessions[..3].iter().all(|s| !s["task"].is_null()));
        assert_eq!(sessions[0]["id"], "live-p1-idle");
        assert_eq!(sessions[3]["id"], "saved-p1");
        // Running counts both running and waiting turns.
        assert_eq!(p1["running"], 2);
        assert_eq!(p1["waiting_on_user"], 1);

        let p2 = &groups[2];
        assert_eq!(p2["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(p2["running"], 1);
        assert_eq!(p2["waiting_on_user"], 1);

        let unassigned = &groups[0];
        assert_eq!(unassigned["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(unassigned["running"], 0);
        assert_eq!(unassigned["waiting_on_user"], 0);
    }

    #[test]
    fn group_overview_of_nothing_is_empty() {
        assert!(group_overview(Vec::new()).is_empty());
    }

    fn trajectory_state(store: Store) -> Shared {
        let reporter: Reporter = Arc::new(|_| {});
        let extensions = Arc::new(ExtensionState {
            base_tools: ToolRegistry::new(),
            skills: Arc::new(Vec::new()),
            agent_defs: Arc::new(Vec::new()),
            mcp: Value::Null,
            active: Some(settings::Desktop::default()),
            desktop_mcp: crate::extensions::mcp::Servers::default(),
            disabled_skills: Arc::new(Vec::new()),
            plugins: Value::Null,
        });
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
        let live = build_live(
            &extensions,
            &reporter,
            &Forks::default(),
            Ok(Client::new(providers).unwrap()),
        );
        Arc::new(AppState {
            desktop_config: settings::Desktop::default(),
            extensions: RwLock::new(extensions),
            reload_lock: Default::default(),
            reporter,
            forks: Forks::default(),
            live: RwLock::new(live),
            tasks: Mutex::new(BTreeMap::new()),
            session_changes: tokio::sync::Mutex::new(()),
            next_id: AtomicU64::new(1),
            token: "test".into(),
            workspace: None,
            store: Some(store),
            history: None,
            schedules: None,
        })
    }

    fn trajectory_meta(id: &str) -> crate::session::Meta {
        crate::session::Meta {
            id: id.into(),
            archived: false,
            cwd: ".".into(),
            title: "trajectory test".into(),
            model: "test/model".into(),
            system: None,
            tools: None,
            effort: None,
            tool_mode: None,
            browser_mode: None,
            project_id: Some("p1".into()),
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 1,
            updated: 2,
            messages: 1,
            elapsed: 3,
            worktree: None,
        }
    }

    #[tokio::test]
    async fn trajectory_reads_saved_events_and_exports_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let meta = trajectory_meta("sess-trajectory");
        let message = crate::llm::Message::user(vec![json!({"type": "text", "text": "hi"})]);
        store.save(&meta, std::slice::from_ref(&message)).unwrap();
        store
            .save_trajectory(
                &meta.id,
                &[
                    json!({"type": "user", "text": "hi"}),
                    json!({"type": "tool_call", "id": "t1", "name": "bash", "input": {"command": "ls"}}),
                    json!({"type": "thinking_end", "elapsed_seconds": 0.25}),
                ],
            )
            .unwrap();
        let state = trajectory_state(store);

        let data = load_trajectory_data(&state, &meta.id).unwrap();
        assert_eq!(data.source, "trajectory");
        assert_eq!(data.events.len(), 3);
        assert_eq!(data.events[0]["index"], 0);
        assert_eq!(data.events[1]["type"], "tool_call");
        assert_eq!(data.events[2]["duration_ms"], 250);
        assert!(!data.document()["notice"].as_str().unwrap().is_empty());

        let response = trajectory_export(State(state.clone()), Path(meta.id.clone()))
            .await
            .unwrap();
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/x-ndjson; charset=utf-8"
        );
        assert!(
            response
                .headers()
                .get(header::CONTENT_DISPOSITION)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("attachment")
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let lines: Vec<Value> = String::from_utf8(body.to_vec())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["type"], "header");
        assert_eq!(lines[0]["session_id"], meta.id);
        assert_eq!(lines[0]["event_count"], 3);
        assert_eq!(lines[1]["type"], "user");
        assert_eq!(lines[3]["duration_ms"], 250);
    }

    #[tokio::test]
    async fn trajectory_falls_back_to_messages_and_rejects_missing_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let meta = trajectory_meta("sess-fallback");
        let messages = vec![
            crate::llm::Message::user(vec![json!({"type": "text", "text": "fix it"})]),
            crate::llm::Message {
                role: "assistant",
                content: vec![
                    json!({"type": "tool_use", "id": "call-1", "name": "bash", "input": {"command": "ls"}}),
                ],
                source: Some("test/model".into()),
                at: Some(10),
            },
            crate::llm::Message::user(vec![
                json!({"type": "tool_result", "tool_use_id": "call-1", "content": "ok", "is_error": false}),
            ]),
        ];
        store.save(&meta, &messages).unwrap();
        let state = trajectory_state(store);

        let data = load_trajectory_data(&state, &meta.id).unwrap();
        assert_eq!(data.source, "messages");
        let kinds: Vec<&str> = data
            .events
            .iter()
            .filter_map(|event| event["type"].as_str())
            .collect();
        assert_eq!(kinds, vec!["user", "tool_call", "tool_result"]);
        assert_eq!(data.events[1]["at"], 10);
        assert_eq!(data.events[2]["name"], "bash");

        let missing = load_trajectory_data(&state, "does-not-exist").unwrap_err();
        assert_eq!(missing.0, StatusCode::NOT_FOUND);
        let invalid = load_trajectory_data(&state, "../escape").unwrap_err();
        assert_eq!(invalid.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn trajectory_reads_live_task_events_before_save() {
        let (task, dir) = test_task(31, "live", Some("p1"));
        let session = task.session_id().expect("a recorded task has a session");
        task.push(json!({"type": "tool_call", "id": "t1", "name": "read", "input": {"path": "a"}}));
        let state = trajectory_state(Store::new(dir.path()));
        state.tasks.lock().unwrap().insert(task.id, task.clone());

        let data = load_trajectory_data(&state, &session).unwrap();
        assert_eq!(data.source, "trajectory");
        assert_eq!(data.events.len(), 1);
        assert_eq!(data.events[0]["type"], "tool_call");
        assert_eq!(data.session["live"], true);
        assert_eq!(data.session["status"], "idle");
    }

    #[test]
    fn session_read_excerpts_drop_media_reasoning_and_oversized_results() {
        let messages = vec![
            crate::llm::Message {
                role: "assistant",
                content: vec![
                    json!({"type": "openai_reasoning", "item": {"type": "reasoning", "summary": [], "content": [{"type": "reasoning_text", "text": "secret thoughts"}]}}),
                    json!({"type": "tool_use", "id": "t1", "name": "session_read", "input": {"code": "x".repeat(5000)}}),
                ],
                source: Some("test/model".into()),
                at: Some(10),
            },
            crate::llm::Message::user(vec![
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "A".repeat(200_000)}}),
                json!({"type": "tool_result", "tool_use_id": "t1", "content": "log ".repeat(200_000), "is_error": false}),
                json!({"type": "text", "text": "keep this answer"}),
            ]),
        ];
        let excerpt = read_excerpt(&messages);
        let text = serde_json::to_string(&excerpt).unwrap();
        assert!(!text.contains("secret thoughts"));
        assert!(!text.contains("AAAAAAAA"));
        assert!(text.contains("[image omitted]"));
        assert!(text.contains("keep this answer"));
        assert!(text.len() < 40_000, "excerpt too large: {}", text.len());
    }
}

/// Groups overview rows by their project, with live tasks ahead of saved
/// sessions and per-group counts of running and user-blocked sessions.
pub(crate) fn group_overview(items: Vec<Value>) -> Vec<Value> {
    let mut groups: BTreeMap<Option<String>, Vec<Value>> = BTreeMap::new();
    for item in items {
        let key = item["project_id"].as_str().map(str::to_string);
        groups.entry(key).or_default().push(item);
    }
    groups
        .into_iter()
        .map(|(project_id, mut sessions)| {
            sessions.sort_by(|a, b| {
                let active = |v: &Value| !v["task"].is_null();
                active(b).cmp(&active(a))
            });
            json!({
                "project_id": project_id,
                "sessions": sessions,
                "running": sessions.iter().filter(|s| s["status"] == "running" || s["status"] == "waiting").count(),
                "waiting_on_user": sessions.iter().filter(|s| s["waiting_on_user"] == true).count(),
            })
        })
        .collect()
}
