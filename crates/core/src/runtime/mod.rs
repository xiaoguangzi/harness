//! One control plane per conversation. The agent owns the model transcript,
//! this runtime owns in-flight calls and processes, and the workspace scheduler
//! owns resource exclusion across conversations. A steer never starts another
//! model request until the current batch has produced one result per call.

mod dispatcher;
pub(crate) mod executor;
mod manager;
mod metrics;
pub(crate) mod script;
pub mod store;
pub mod supervisor;
mod task;
mod wait;
pub(crate) use manager::Ticket;
pub use manager::recovery::RecoveryManager;
pub use manager::{MAX_EVENTS, MAX_FINISHED, TaskManager, now_ms};
pub use metrics::{Metrics, Sample};
pub use task::*;
pub(crate) mod process;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::agent::Inbox;
use crate::extensions::mcp::Tasks as McpTasks;
use crate::tools::scheduling;
use crate::tools::shells::Shells;
use serde::Serialize;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

pub use dispatcher::OnSteer;
pub(crate) use dispatcher::{acquire, admission, dispatch, steerable};

/// Enqueue for the next normal boundary, or request a boundary now.
/// A hard stop is separate: the frontend cancels the owning turn future.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Queue,
    #[default]
    Steer,
}

/// Who a call or resource belongs to, so waits and conflicts read across
/// conversations and subagents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Identity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
}

impl Identity {
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(session) = &self.session {
            parts.push(format!("session {session}"));
        }
        if let Some(task) = self.task {
            parts.push(format!("task {task}"));
        }
        if let Some(agent) = &self.agent {
            match &self.agent_type {
                Some(kind) if agent != "main" => parts.push(format!("subagent {agent} ({kind})")),
                _ => parts.push(format!("agent {agent}")),
            }
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub(crate) enum Phase {
    Preparing,
    Permission,
    #[serde(rename = "permission")]
    Approval,
    #[serde(rename = "waiting")]
    Question,
    Resource {
        resource: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        owner_task: Option<String>,
        owner: String,
        background: Option<String>,
        queued: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        holder: Option<Identity>,
    },
    Running,
    Finishing,
    Capacity,
    Waiting {
        tasks: Vec<String>,
    },
    PostHook,
}

impl Phase {
    fn name(&self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Permission | Self::Approval => "permission",
            Self::Question => "waiting",
            Self::Resource { .. } => "resource",
            Self::Running => "running",
            Self::Finishing => "finishing",
            Self::Capacity => "capacity",
            Self::Waiting { .. } => "waiting",
            Self::PostHook => "post_hook",
        }
    }

    /// Lower means a more direct reason the task cannot advance. A call
    /// finishing or running a post hook yields to a new instruction, but must
    /// not hide another call blocked on a resource, permission or dependency.
    fn wait_priority(&self) -> u8 {
        match self {
            Self::Resource { .. }
            | Self::Permission
            | Self::Approval
            | Self::Question
            | Self::Waiting { .. }
            | Self::Capacity => 0,
            Self::Finishing => 1,
            Self::PostHook => 2,
            Self::Preparing => 3,
            Self::Running => u8::MAX,
        }
    }

    fn reason(&self, tool: &str) -> String {
        match self {
            Self::Preparing => format!("preparing {tool}"),
            Self::Question => "waiting for your answer".to_owned(),
            Self::Permission | Self::Approval => format!("{tool} is waiting for permission"),
            Self::Resource {
                resource,
                owner,
                background,
                queued,
                holder,
                ..
            } => {
                let mut by = owner.clone();
                if let Some(holder) = holder {
                    let described = holder.describe();
                    if !described.is_empty() {
                        by.push_str(&format!(" ({described})"));
                    }
                }
                if let Some(background) = background {
                    by.push_str(&format!(", background {background}"));
                }
                format!(
                    "waiting for {resource} held by {by}{}",
                    if *queued { ", queued" } else { "" }
                )
            }
            Self::Running => format!("running {tool}"),
            Self::Finishing => format!("finishing {tool} before handling the new instruction"),
            Self::Capacity => "waiting for a background slot".to_owned(),
            Self::Waiting { tasks } => format!("waiting for {}", tasks.join(", ")),
            Self::PostHook => "running post-tool hook".to_owned(),
        }
    }
}

#[derive(Clone, Serialize)]
struct Task {
    id: u64,
    runtime_task: TaskId,
    call_id: String,
    tool: String,
    parent: Option<u64>,
    #[serde(flatten)]
    phase: Phase,
    #[serde(skip)]
    since: Instant,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    #[serde(flatten)]
    task: &'a Task,
    #[serde(flatten)]
    identity: &'a Identity,
    elapsed_ms: u64,
    reason: String,
}

/// The first call a task is waiting on, flattened for status queries and
/// events: status, wait reason, resource, holder and actor identity together.
#[derive(Serialize)]
struct Wait {
    call: u64,
    tool: String,
    phase: &'static str,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    background: Option<String>,
    queued: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tasks: Vec<String>,
    #[serde(flatten)]
    actor: Identity,
    #[serde(skip_serializing_if = "Option::is_none")]
    holder: Option<Identity>,
}

/// Live state is independent of the agent mutex. Terminal results belong to
/// the ordered transcript; background processes remain in the process table.
pub struct Runtime {
    pub(crate) inbox: Arc<Inbox>,
    pub(crate) shells: Arc<Shells>,
    mcp_tasks: Arc<McpTasks>,
    manager: Arc<TaskManager>,
    listeners: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
}

tokio::task_local! {
    static SESSION: Arc<Runtime>;
    static CALL: Call;
    static ORDER: Arc<FileOrder>;
}

impl Runtime {
    pub(crate) fn new(inbox: Arc<Inbox>) -> Arc<Self> {
        Arc::new_cyclic(|weak: &Weak<Runtime>| {
            let manager = TaskManager::new();
            inbox.attach(&manager);
            let shells = Arc::new(Shells::with_executors(
                inbox.clone(),
                manager.executors.clone(),
            ));
            shells.attach_runtime(weak);
            Self {
                shells,
                mcp_tasks: Arc::new(McpTasks::new(inbox.clone(), manager.executors.clone())),
                inbox,
                manager,
                listeners: Mutex::default(),
            }
        })
    }

    pub async fn scope<F: Future>(self: Arc<Self>, future: F) -> F::Output {
        SESSION.scope(self, future).await
    }

    /// Names the conversation, task and subagent this runtime belongs to.
    pub fn set_identity(&self, identity: Identity) {
        self.manager.set_identity(identity);
        self.changed();
    }

    pub fn identity(&self) -> Identity {
        self.manager.identity()
    }

    pub fn manager(&self) -> &Arc<TaskManager> {
        &self.manager
    }

    /// Calls `listener` after any change to live calls, waits or resources.
    /// Listeners run after the runtime locks are released, so they may read
    /// `snapshot` or `wait` without deadlocking.
    pub fn on_change(&self, listener: impl Fn() + Send + Sync + 'static) {
        self.listeners.lock().unwrap().push(Arc::new(listener));
    }

    pub(crate) fn changed(&self) {
        let listeners: Vec<_> = self.listeners.lock().unwrap().clone();
        for listener in listeners {
            listener();
        }
    }

    /// Finite background work that should wake the conversation. Services
    /// outlive the turn and do not make the CLI wait indefinitely.
    pub fn pending(&self) -> usize {
        self.shells.pending() + self.mcp_tasks.pending()
    }

    /// The long-running MCP tasks of this conversation.
    pub fn mcp_tasks(&self) -> Arc<McpTasks> {
        self.mcp_tasks.clone()
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let identity = self.identity();
        let tasks = self.manager.live();
        let live: Vec<_> = tasks
            .iter()
            .map(|task| Snapshot {
                task,
                identity: &identity,
                elapsed_ms: task.since.elapsed().as_millis() as u64,
                reason: task.phase.reason(&task.tool),
            })
            .collect();
        let calls = serde_json::json!(live);
        drop(tasks);
        let identity_fields = serde_json::to_value(&identity)
            .ok()
            .and_then(|fields| fields.as_object().cloned());
        let annotate = |items: &mut Vec<serde_json::Value>| {
            let Some(fields) = &identity_fields else {
                return;
            };
            for item in items {
                if let Some(object) = item.as_object_mut() {
                    for (key, value) in fields {
                        object.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
        };
        let mut processes = self.shells.snapshot();
        annotate(&mut processes);
        let mut mcp_tasks = self.mcp_tasks.snapshot();
        annotate(&mut mcp_tasks);
        serde_json::json!({ "calls": calls, "processes": processes, "tasks": mcp_tasks })
    }

    /// The call this task is waiting on, if any, with the resource, holder
    /// and actor identity flattened for status queries and events. Direct
    /// blockers (`Resource`, `Permission`, `Waiting`, `Capacity`) take
    /// precedence over `Finishing`, `PostHook` and `Preparing`; within a
    /// tier the oldest call wins.
    pub fn wait(&self) -> Option<serde_json::Value> {
        let identity = self.identity();
        let tasks = self.manager.live();
        let task = tasks
            .iter()
            .filter(|task| !matches!(task.phase, Phase::Running))
            .min_by_key(|task| (task.phase.wait_priority(), task.id))?;
        let (resource, owner, background, queued, waiting, holder) = match &task.phase {
            Phase::Resource {
                resource,
                owner,
                background,
                queued,
                holder,
                ..
            } => (
                Some(resource.clone()),
                Some(owner.clone()),
                background.clone(),
                *queued,
                Vec::new(),
                holder.clone(),
            ),
            Phase::Waiting { tasks } => (None, None, None, false, tasks.clone(), None),
            _ => (None, None, None, false, Vec::new(), None),
        };
        let wait = Wait {
            call: task.id,
            tool: task.tool.clone(),
            phase: task.phase.name(),
            reason: task.phase.reason(&task.tool),
            resource,
            owner,
            background,
            queued,
            tasks: waiting,
            actor: identity,
            holder,
        };
        serde_json::to_value(wait).ok()
    }
}

pub(crate) fn current() -> Option<Arc<Runtime>> {
    SESSION.try_with(Clone::clone).ok()
}

type Progress = UnboundedSender<(u64, Vec<String>)>;

/// Depend only on preceding changes to the same file. Register these
/// dependencies in declaration order (model order for a top-level batch and
/// script order for calls a `code` script submits), before hooks or permission
/// checks can finish out of order. We acquire actual resources on the final
/// input.
#[derive(Default)]
pub(crate) struct Batch {
    order: Arc<FileOrder>,
}

impl Batch {
    pub(crate) fn schedule<F: Future>(
        &mut self,
        id: &str,
        tool: &str,
        files: Vec<String>,
        progress: Progress,
        run: F,
    ) -> impl Future<Output = F::Output> + use<F> {
        let (claim, order) = if tool == "code" {
            self.order.script(id)
        } else {
            (self.order.claim(id, tool, &files), self.order.clone())
        };
        let id = id.to_owned();
        let tool = tool.to_owned();
        async move {
            call(
                &id,
                &tool,
                Some(progress),
                ORDER.scope(order, async move {
                    let _claim = claim.ready().await;
                    run.await
                }),
            )
            .await
        }
    }
}

/// Keeps writes to one file in declaration order, independently of the resource
/// scheduler (which serializes an admitted set of full claims but cannot see a
/// call's place before its hooks and permissions finish). Different files stay
/// independent. A call registers before its hooks run and holds its place
/// until it finishes or is dropped.
#[derive(Default)]
pub(crate) struct FileOrder {
    writers: Mutex<Writers>,
}

type Predecessor = (String, watch::Receiver<()>);

#[derive(Clone, Default)]
struct Writers {
    files: HashMap<String, Predecessor>,
    scripts: Vec<Predecessor>,
}

impl FileOrder {
    /// A script's write targets are only known when it runs. Give it a
    /// snapshot of its predecessors. Future top-level writes wait for this
    /// script; the script never waits for those future writes or itself.
    /// Reads, shell commands and unrelated non-file calls can still start.
    fn script(&self, id: &str) -> (FileClaim, Arc<Self>) {
        let mut writers = self.writers.lock().unwrap();
        let order = Arc::new(Self {
            writers: Mutex::new(writers.clone()),
        });
        let (tx, rx) = watch::channel(());
        writers.scripts.push((format!("code {id}"), rx));
        (
            FileClaim {
                previous: vec![],
                _release: vec![tx],
            },
            order,
        )
    }

    pub(crate) fn claim(&self, id: &str, tool: &str, files: &[String]) -> FileClaim {
        if files.is_empty() {
            return FileClaim::none();
        }
        let name = format!("{tool} {id}");
        let mut order = self.writers.lock().unwrap();
        let mut seen = HashSet::new();
        let mut previous = order.scripts.clone();
        let mut release = Vec::new();
        for key in files {
            if !seen.insert(key.as_str()) {
                continue;
            }
            let (tx, rx) = watch::channel(());
            if let Some(prev) = order.files.insert(key.clone(), (name.clone(), rx)) {
                previous.push(prev);
            }
            release.push(tx);
        }
        previous.retain(|(_, rx)| rx.has_changed().is_ok());
        FileClaim {
            previous,
            _release: release,
        }
    }
}

/// A call's place in the same-file order: wait for earlier declared writers,
/// then hold later ones back until this claim is dropped.
pub(crate) struct FileClaim {
    previous: Vec<Predecessor>,
    _release: Vec<watch::Sender<()>>,
}

impl FileClaim {
    pub(crate) fn none() -> Self {
        Self {
            previous: Vec::new(),
            _release: Vec::new(),
        }
    }

    /// Wait for the writers declared before this call on the same files. A
    /// dropped wait (hard stop or cancelled future) releases the successors.
    pub(crate) async fn ready(mut self) -> Self {
        if self.previous.is_empty() {
            return self;
        }
        let tasks: Vec<String> = self.previous.iter().map(|(name, _)| name.clone()).collect();
        phase(Phase::Waiting { tasks });
        for (_, wait) in &mut self.previous {
            tokio::select! {
                _ = cancelled() => return self,
                _ = wait.changed() => {}
            }
        }
        self.previous.clear();
        self
    }
}

impl Drop for FileClaim {
    fn drop(&mut self) {
        // A cancelled middle writer must not remove a dependency of its
        // successors. Forward its fence until every predecessor is done.
        if self.previous.is_empty() || self._release.is_empty() {
            return;
        }
        let previous = std::mem::take(&mut self.previous);
        let release = std::mem::take(&mut self._release);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                for (_, mut wait) in previous {
                    let _ = wait.changed().await;
                }
                drop(release);
            });
        }
    }
}

/// The file-order tracker of the running batch (shared with nested `code`
/// calls), or a fresh one for a script run outside a batch.
pub(crate) fn file_order() -> Arc<FileOrder> {
    ORDER.try_with(Clone::clone).unwrap_or_default()
}

struct Call {
    runtime: Arc<Runtime>,
    ticket: Ticket,
    returned: std::cell::Cell<bool>,
    tool: String,
    id: u64,
    root_id: String,
    progress: Option<Progress>,
}

impl Drop for Call {
    fn drop(&mut self) {
        self.ticket.close_call(self.returned.get());
        self.runtime.changed();
    }
}

/// Scoped rather than spawned: permission, worktree, checkpoint and sandbox
/// task locals and drop-based cancellation follow every nested call.
pub(crate) async fn call<F: Future>(
    call_id: &str,
    tool: &str,
    progress: Option<Progress>,
    future: F,
) -> F::Output {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let Some(runtime) = current() else {
        return future.await;
    };
    let (parent, root_id, progress) = CALL
        .try_with(|call| (Some(call.id), call.root_id.clone(), call.progress.clone()))
        .unwrap_or_else(|_| (None, call_id.to_owned(), progress));
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let ticket = runtime.manager.register(
        Task {
            id,
            runtime_task: String::new(),
            call_id: call_id.to_owned(),
            tool: tool.to_owned(),
            parent,
            phase: Phase::Preparing,
            since: Instant::now(),
        },
        ticket().map(|t| t.id().to_owned()),
    );
    runtime.changed();
    CALL.scope(
        Call {
            runtime,
            ticket,
            tool: tool.to_owned(),
            returned: std::cell::Cell::new(false),
            id,
            root_id,
            progress,
        },
        async move {
            let result = future.await;
            CALL.with(|call| call.returned.set(true));
            result
        },
    )
    .await
}

pub(crate) fn ticket() -> Option<Ticket> {
    CALL.try_with(|call| call.ticket.clone()).ok()
}

pub(crate) fn outcome(error: bool) {
    if error && let Some(ticket) = ticket() {
        ticket.failed();
    }
}

pub(crate) fn skipped() {
    if let Some(ticket) = ticket() {
        ticket.skipped();
    }
}

pub(crate) async fn cancelled() {
    match ticket() {
        Some(ticket) => ticket.cancelled().await,
        None => std::future::pending().await,
    }
}

fn capacity_refused() {
    if let Some(runtime) = current() {
        runtime.manager.capacity_refused();
    }
}

/// Forked conversations pair with the outer model's tool_use.
pub(crate) fn call_id() -> Option<String> {
    CALL.try_with(|call| call.root_id.clone()).ok()
}

pub(crate) struct Waiting(Option<(u64, Progress)>);

pub(crate) fn waiting(tasks: Vec<String>) -> Waiting {
    phase(Phase::Waiting {
        tasks: tasks.clone(),
    });
    let context = CALL
        .try_with(|call| call.progress.clone().map(|tx| (call.id, tx)))
        .ok()
        .flatten();
    if let Some((id, tx)) = &context {
        let _ = tx.send((*id, tasks));
    }
    Waiting(context)
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some((id, tx)) = &self.0 {
            let _ = tx.send((*id, Vec::new()));
        }
    }
}

pub(crate) fn phase(phase: Phase) {
    let _ = CALL.try_with(|call| {
        call.ticket.phase(phase);
        call.runtime.changed();
    });
}

pub(crate) fn requester() -> scheduling::Requester {
    CALL.try_with(|call| {
        let owner = format!("{} #{}", call.tool, call.id);
        let identity = call.runtime.identity();
        scheduling::Requester {
            owner,
            runtime_task: Some(call.ticket.id().to_owned()),
            session: identity.session,
            task: identity.task,
            agent: identity.agent,
            agent_type: identity.agent_type,
        }
    })
    .unwrap_or_else(|_| scheduling::Requester::new("workspace operation"))
}

/// Wait for the same message to survive the grace period. A withdrawn
/// message cannot lend its deadline to a subsequent one.
pub(crate) async fn steer_after(inbox: &Inbox, grace: Duration) -> u64 {
    loop {
        let id = inbox.steering().await;
        if grace.is_zero() {
            return id;
        }
        tokio::select! {
            _ = inbox.removed(id) => continue,
            _ = tokio::time::sleep(grace) => if inbox.waiting(id) { return id; },
        }
    }
}

pub(crate) async fn steering() {
    let Some(runtime) = current() else {
        return std::future::pending().await;
    };
    runtime.inbox.steering().await;
}

/// Leave time for a nearly finished call and for withdrawing a message.
pub(crate) async fn yield_requested() -> u64 {
    let Some(runtime) = current() else {
        return std::future::pending().await;
    };
    steer_after(&runtime.inbox, Duration::from_millis(350)).await
}
