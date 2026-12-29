//! One journal and sequence per conversation. A subagent has its own quota
//! and executor namespace, and joins the parent's journal before its first
//! call. Executor callbacks are never invoked with the journal locked.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::watch;

pub(super) mod recovery;
use super::metrics::{Clock, Metrics, ms};
use super::store::{TaskStore, Transition};
use super::task::*;
use super::{Delivery, Identity, OnSteer, Phase, Task};

pub const MAX_EVENTS: usize = 2048;
pub const MAX_FINISHED: usize = 256;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Owned by the manager for the duration of the handoff. The executor must
/// retain the actual lease until `finish`, including while cancelling.
type Cancel = Arc<dyn Fn() + Send + Sync>;

struct Running {
    view: TaskView,
    scope: u64,
    call: Task,
    visible: bool,
    clock: Clock,
    cancel: watch::Sender<bool>,
    stop: Option<Cancel>,
    launching: Option<Box<super::supervisor::ProcessRecord>>,
    reserved: Option<tokio::sync::OwnedSemaphorePermit>,
    completion: Option<Arc<OnceLock<TaskView>>>,
    adoption: Option<tokio::sync::oneshot::Sender<crate::tools::shells::Adopted>>,
    failed: bool,
    cancelled: bool,
}

impl Running {
    fn snapshot(&self) -> TaskView {
        let mut view = self.view.clone();
        let now = Instant::now();
        view.elapsed_ms = ms(now.duration_since(self.clock.start));
        view.timing = self.clock.at(&self.call.phase, now);
        view
    }
}

/// The bounded in-memory task store is also the live projection. Retain all
/// active calls, even if a long-lived service outlasts the event window.
#[derive(Default)]
struct State {
    seq: u64,
    active: BTreeMap<TaskId, Running>,
    finished: VecDeque<TaskView>,
    events: VecDeque<Arc<TaskEvent>>,
    metrics: Metrics,
}

impl State {
    fn find(&self, id: &str) -> Option<TaskView> {
        self.active
            .get(id)
            .map(Running::snapshot)
            .or_else(|| self.finished.iter().rev().find(|t| t.id() == id).cloned())
    }
}

struct Journal {
    store: Option<Arc<dyn TaskStore>>,
    lease: Option<Arc<std::fs::File>>,
    last_shell: u64,
    last_mcp: u64,
    session: String,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
}

impl Journal {
    fn new(session: String) -> Self {
        Self {
            session,
            store: None,
            lease: None,
            last_shell: 0,
            last_mcp: 0,
            state: Mutex::default(),
            changed: watch::channel(0).0,
        }
    }

    // Call with state locked so a cursor always names a committed transition.
    fn publish(
        &self,
        state: &mut State,
        event: &str,
        task: Option<TaskView>,
        queue: Option<QueueChange>,
    ) {
        state.seq += 1;
        let event = Arc::new(TaskEvent {
            v: VERSION,
            seq: state.seq,
            at: now_ms(),
            session_id: self.session.clone(),
            event_type: event.to_owned(),
            task,
            queue,
        });
        if let Some(store) = &self.store {
            let metrics = event
                .task
                .as_ref()
                .filter(|t| t.state.terminal() || t.background)
                .map(|_| Box::new(state.metrics.clone()));
            let process = event
                .task
                .as_ref()
                .and_then(|view| state.active.get_mut(view.id()))
                .and_then(|task| task.launching.take());
            store.append(Transition {
                lease: self.lease.clone(),
                event: event.clone(),
                metrics,
                process,
            });
        }
        state.events.push_back(event);
        if state.events.len() > MAX_EVENTS {
            state.events.pop_front();
        }
        self.changed.send_replace(state.seq);
    }

    fn update(&self, state: &mut State, id: &str, event: &str) {
        let Some(task) = state.active.get_mut(id) else {
            return;
        };
        task.view.seq = state.seq + 1;
        task.view.updated_at = now_ms();
        let snapshot = task.snapshot();
        self.publish(state, event, Some(snapshot), None);
    }

    fn terminal(&self, state: &mut State, id: &str, outcome: TaskState, code: Option<i32>) {
        let Some(task) = state.active.remove(id) else {
            return;
        };
        let mut view = task.snapshot();
        view.state = outcome;
        if view.recovery.as_deref() == Some("adoptable") {
            view.recovery = Some("finished".into());
        }
        view.seq = state.seq + 1;
        view.updated_at = now_ms();
        view.duration_ms = Some(view.elapsed_ms);
        view.wait = None;
        view.phase = "ended".into();
        view.exit_code = code.or(view.exit_code);
        view.error = match outcome {
            TaskState::Failed => Some("execution_failed".into()),
            TaskState::Cancelled => Some("cancelled".into()),
            TaskState::Interrupted => Some("interrupted".into()),
            _ => None,
        };
        if task.clock.contended {
            state
                .metrics
                .resource_wait_ms
                .record(view.timing.resource_wait_ms);
        }
        if task.clock.capacity {
            state
                .metrics
                .capacity_wait_ms
                .record(view.timing.capacity_wait_ms);
        }
        if let Some(cell) = task.completion {
            let _ = cell.set(view.clone());
        }
        state.metrics.finish(&view, task.clock.admitted.is_some());
        state.finished.push_back(view.clone());
        if state.finished.len() > MAX_FINISHED {
            state.finished.pop_front();
        }
        self.publish(state, outcome.event(), Some(view), None);
    }
}

#[derive(Default)]
struct Messages {
    pending: BTreeMap<u64, Instant>,
    delivered: Vec<Instant>,
    responding: Vec<Instant>,
}

pub struct TaskManager {
    scope: u64,
    identity: Mutex<Identity>,
    parent: Mutex<Option<TaskId>>,
    journal: OnceLock<Arc<Journal>>,
    messages: Mutex<Messages>,
    pub(crate) executors: Arc<super::executor::Executors>,
}

impl TaskManager {
    pub(crate) fn new() -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(Self {
            scope: NEXT.fetch_add(1, Ordering::Relaxed),
            journal: OnceLock::new(),
            identity: Mutex::default(),
            parent: Mutex::default(),
            messages: Mutex::default(),
            executors: Arc::default(),
        })
    }

    fn journal(&self) -> &Arc<Journal> {
        self.journal.get_or_init(|| {
            let session = self
                .identity()
                .session
                .unwrap_or_else(|| format!("local_{}", crate::util::random_token()));
            Arc::new(Journal::new(session))
        })
    }

    pub(super) fn set_identity(&self, identity: Identity) {
        *self.identity.lock().unwrap() = identity;
    }
    pub(super) fn identity(&self) -> Identity {
        self.identity.lock().unwrap().clone()
    }

    pub(crate) fn attach(&self, owner: &Self) {
        let _ = self.journal.set(owner.journal().clone());
    }

    pub(crate) fn set_parent(&self, parent: &Ticket) {
        *self.parent.lock().unwrap() = Some(parent.id.clone());
    }

    pub(super) fn register(&self, call: Task, parent: Option<TaskId>) -> Ticket {
        let kind = TaskKind::for_tool(&call.tool);
        self.begin(call, parent, kind, self.identity().agent, true)
    }

    fn begin(
        &self,
        mut call: Task,
        parent: Option<TaskId>,
        kind: TaskKind,
        agent_id: Option<String>,
        visible: bool,
    ) -> Ticket {
        let journal = self.journal().clone();
        let (cancel, signal) = watch::channel(false);
        let id = format!("t_{}", crate::util::random_token());
        call.runtime_task = id.clone();
        let parent = parent.or_else(|| self.parent.lock().unwrap().clone());
        let created_at = now_ms();
        let view = TaskView {
            descriptor: TaskDescriptor {
                id: id.clone(),
                session_id: journal.session.clone(),
                agent_id,
                call_id: (!call.call_id.is_empty()).then(|| call.call_id.clone()),
                parent,
                kind,
                tool: call.tool.clone(),
                cancel: OnSteer::Finish,
                created_at,
                access: None,
                input_digest: None,
            },
            state: TaskState::Queued,
            durability: if journal.store.is_some() {
                Durability::Recoverable
            } else {
                Durability::Ephemeral
            },
            phase: "preparing".into(),
            wait: Some(WaitReason::Hook),
            background: false,
            handle: None,
            elapsed_ms: 0,
            updated_at: created_at,
            seq: 0,
            timing: Timings::default(),
            duration_ms: None,
            exit_code: None,
            result_ref: None,
            error: None,
            recovery: None,
        };
        let mut state = journal.state.lock().unwrap();
        if view
            .descriptor
            .parent
            .as_deref()
            .and_then(|id| state.active.get(id))
            .is_some_and(|parent| *parent.cancel.borrow())
        {
            cancel.send_replace(true);
        }
        state.active.insert(
            id.clone(),
            Running {
                call,
                view,
                scope: self.scope,
                clock: Clock::new(),
                visible,
                cancel,
                stop: None,
                launching: None,
                reserved: None,
                completion: None,
                adoption: None,
                failed: false,
                cancelled: false,
            },
        );
        journal.update(&mut state, &id, "task.queued");
        drop(state);
        Ticket {
            id,
            journal,
            signal,
        }
    }

    pub(crate) fn subagent(&self, agent: &str, stop: impl Fn() + Send + Sync + 'static) -> Ticket {
        let call = Task {
            id: 0,
            runtime_task: String::new(),
            call_id: super::call_id().unwrap_or_default(),
            tool: "agent".into(),
            parent: None,
            phase: Phase::Preparing,
            since: Instant::now(),
        };
        let ticket = self.begin(
            call,
            super::ticket().map(|t| t.id),
            TaskKind::Subagent,
            Some(agent.into()),
            false,
        );
        ticket.phase(Phase::Running);
        ticket.handoff(agent, TaskKind::Subagent, stop);
        ticket
    }

    pub(super) fn live(&self) -> Vec<Task> {
        let Some(journal) = self.journal.get() else {
            return vec![];
        };
        let mut tasks = journal
            .state
            .lock()
            .unwrap()
            .active
            .values()
            .filter(|t| t.scope == self.scope && t.visible)
            .map(|t| t.call.clone())
            .collect::<Vec<_>>();
        tasks.sort_unstable_by_key(|t| t.id);
        tasks
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        let journal = self.journal();
        let state = journal.state.lock().unwrap();
        let mut tasks: Vec<_> = state
            .finished
            .iter()
            .cloned()
            .chain(state.active.values().map(Running::snapshot))
            .collect();
        tasks.sort_unstable_by_key(|t| t.seq);
        TaskSnapshot {
            v: VERSION,
            seq: state.seq,
            session_id: journal.session.clone(),
            tasks,
        }
    }

    pub(super) fn capacity_refused(&self) {
        self.journal()
            .state
            .lock()
            .unwrap()
            .metrics
            .capacity_refusal_count += 1;
    }

    pub fn has_detached(&self) -> bool {
        self.journal.get().is_some_and(|journal| {
            journal
                .state
                .lock()
                .unwrap()
                .active
                .values()
                .any(|task| task.adoption.is_some())
        })
    }

    pub fn metrics(&self) -> Metrics {
        let state = self.journal().state.lock().unwrap();
        let mut metrics = state.metrics.clone();
        metrics.background_slots_in_use = state
            .active
            .values()
            .filter(|r| {
                matches!(
                    r.view.descriptor.kind,
                    TaskKind::Service | TaskKind::BackgroundProcess
                )
            })
            .count();
        metrics.subagent_slots_in_use = state
            .active
            .values()
            .filter(|r| r.view.descriptor.kind == TaskKind::Subagent)
            .count();
        metrics
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.journal().changed.subscribe()
    }

    /// None means an invalid or expired cursor. Resync from a snapshot, whose
    /// seq is captured under the same lock, and resume from there.
    pub fn replay(&self, after: u64) -> Option<Vec<Arc<TaskEvent>>> {
        let state = self.journal().state.lock().unwrap();
        if after > state.seq || after < state.seq.saturating_sub(state.events.len() as u64) {
            return None;
        }
        Some(
            state
                .events
                .iter()
                .skip(state.events.len() - (state.seq - after) as usize)
                .cloned()
                .collect(),
        )
    }

    pub fn cancel(&self, id: &str) -> Option<TaskView> {
        let journal = self.journal();
        let mut state = journal.state.lock().unwrap();
        let Some(task) = state.active.get_mut(id) else {
            return state.find(id);
        };
        if task.view.state == TaskState::Cancelling {
            return Some(task.snapshot());
        }
        task.view.state = TaskState::Cancelling;
        task.cancel.send_replace(true);
        let stop = task.stop.clone();
        let script = task.view.descriptor.kind == TaskKind::Script;
        journal.update(&mut state, id, "task.updated");
        // A script owns its admitted foreground calls. Waiting on another
        // task does not imply ownership, and a handed-off handle is independent.
        if script {
            let children: Vec<_> = state
                .active
                .values()
                .filter(|t| !t.view.background && t.view.descriptor.parent.as_deref() == Some(id))
                .map(|t| t.view.id().to_owned())
                .collect();
            for child in children {
                if let Some(t) = state.active.get_mut(&child) {
                    t.cancel.send_replace(true);
                    t.view.state = TaskState::Cancelling;
                    journal.update(&mut state, &child, "task.updated");
                }
            }
        }
        let result = state.find(id);
        drop(state);
        if let Some(stop) = stop {
            stop();
        }
        result
    }

    pub async fn wait(
        &self,
        ids: &[String],
        mode: WaitMode,
        timeout: Duration,
    ) -> Option<WaitOutcome> {
        let mut changes = self.subscribe();
        let until = tokio::time::Instant::now() + timeout;
        let mut timed_out = false;
        // A burst can evict a completed task before a woken waiter polls.
        // Pin only the terminal views a live waiter requested.
        let results = {
            let mut state = self.journal().state.lock().unwrap();
            ids.iter()
                .map(|id| {
                    if let Some(task) = state.active.get_mut(id) {
                        return Some(task.completion.get_or_insert_with(Default::default).clone());
                    }
                    Some(Arc::new(OnceLock::from(state.find(id)?)))
                })
                .collect::<Option<Vec<_>>>()?
        };
        loop {
            changes.borrow_and_update();
            let (seq, tasks) = {
                let state = self.journal().state.lock().unwrap();
                let tasks = ids
                    .iter()
                    .zip(&results)
                    .map(|(id, result)| result.get().cloned().or_else(|| state.find(id)))
                    .collect::<Option<Vec<_>>>()?;
                (state.seq, tasks)
            };
            let done = match mode {
                WaitMode::All => tasks.iter().all(|t| t.state.terminal()),
                WaitMode::Any => tasks.iter().any(|t| t.state.terminal()),
            };
            if done || timed_out {
                return Some(WaitOutcome {
                    v: VERSION,
                    seq,
                    reason: if done { "completed" } else { "timeout" },
                    tasks,
                });
            }
            timed_out = tokio::time::timeout_at(until, changes.changed())
                .await
                .is_err();
        }
    }

    pub(crate) fn queue(
        &self,
        pending: usize,
        entry: Option<(u64, Delivery)>,
        removed: &[u64],
        delivered: bool,
    ) {
        let mut messages = self.messages.lock().unwrap();
        if let Some((id, Delivery::Steer)) = entry {
            messages.pending.insert(id, Instant::now());
        }
        for id in removed {
            if let Some(at) = messages.pending.remove(id)
                && delivered
            {
                messages.delivered.push(at);
            }
        }
        drop(messages);
        let journal = self.journal();
        let queue = QueueChange {
            pending,
            agent_id: self.identity().agent,
        };
        journal.publish(
            &mut journal.state.lock().unwrap(),
            "queue.changed",
            None,
            Some(queue),
        );
    }

    pub(crate) fn request_started(&self) {
        let mut messages = self.messages.lock().unwrap();
        if messages.delivered.is_empty() {
            return;
        }
        let delivered = std::mem::take(&mut messages.delivered);
        let mut state = self.journal().state.lock().unwrap();
        for start in delivered {
            state.metrics.steer_boundary_ms.record(ms(start.elapsed()));
            messages.responding.push(start);
        }
        if let Some(store) = &self.journal().store {
            store.metrics(&self.journal().session, state.metrics.clone());
        }
    }

    pub(crate) fn responded(&self) {
        let responding = std::mem::take(&mut self.messages.lock().unwrap().responding);
        if responding.is_empty() {
            return;
        }
        let mut state = self.journal().state.lock().unwrap();
        for start in responding {
            state
                .metrics
                .message_response_ms
                .record(ms(start.elapsed()));
        }
        if let Some(store) = &self.journal().store {
            store.metrics(&self.journal().session, state.metrics.clone());
        }
    }

    /// Records one worktree creation attempt: setup time for every attempt
    /// and a failure counter when creation or setup failed.
    pub fn worktree_setup(&self, elapsed: Duration, failed: bool) {
        let journal = self.journal();
        let mut state = journal.state.lock().unwrap();
        state
            .metrics
            .worktree_setup_ms
            .record(elapsed.as_millis() as u64);
        if failed {
            state.metrics.worktree_setup_failures += 1;
        }
        if let Some(store) = &journal.store {
            store.metrics(&journal.session, state.metrics.clone());
        }
    }

    /// Records a merge conflict found while settling a worktree.
    pub fn worktree_merge_conflict(&self) {
        let journal = self.journal();
        let mut state = journal.state.lock().unwrap();
        state.metrics.worktree_merge_conflicts += 1;
        if let Some(store) = &journal.store {
            store.metrics(&journal.session, state.metrics.clone());
        }
    }

    /// Persists or updates a worktree lease record.
    pub fn save_worktree(&self, lease: &serde_json::Value) -> anyhow::Result<()> {
        if let Some(store) = &self.journal().store {
            store.save_worktree(lease)?;
        }
        Ok(())
    }

    /// Forgets a worktree lease record after its checkout was removed.
    pub fn remove_worktree(&self, id: &str) -> anyhow::Result<()> {
        if let Some(store) = &self.journal().store {
            store.remove_worktree(id)?;
        }
        Ok(())
    }
}

/// Clones keep the executor's stable ID across the foreground/background
/// boundary. Repeated finish/cancel and late callbacks are harmless.
#[derive(Clone)]
pub(crate) struct Ticket {
    id: TaskId,
    journal: Arc<Journal>,
    signal: watch::Receiver<bool>,
}

impl Ticket {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub async fn cancelled(&self) {
        let _ = self.signal.clone().wait_for(|stop| *stop).await;
    }

    pub(crate) async fn persist_process(
        &self,
        record: super::supervisor::ProcessRecord,
    ) -> anyhow::Result<()> {
        let Some(store) = &self.journal.store else {
            anyhow::bail!("missing process journal")
        };
        {
            let mut state = self.journal.state.lock().unwrap();
            let Some(task) = state.active.get_mut(&self.id) else {
                anyhow::bail!("tool already ended")
            };
            task.view.result_ref = Some(format!("process:{}", self.id));
            task.view.durability = Durability::Adoptable;
            task.launching = Some(Box::new(record));
            self.journal.update(&mut state, &self.id, "task.updated");
        }
        store.flush().await?;
        anyhow::ensure!(
            !*self.signal.borrow(),
            "cancelled before starting the command"
        );
        Ok(())
    }

    pub fn exit_code(&self, code: Option<i32>) {
        if let Some(task) = self.journal.state.lock().unwrap().active.get_mut(&self.id) {
            task.view.exit_code = code;
        }
    }

    pub fn failed(&self) {
        if let Some(t) = self.journal.state.lock().unwrap().active.get_mut(&self.id) {
            t.failed = true;
        }
    }

    pub fn skipped(&self) {
        if let Some(t) = self.journal.state.lock().unwrap().active.get_mut(&self.id) {
            t.cancelled = true;
        }
    }

    pub fn describe(&self, policy: OnSteer, access: &str, digest: String) {
        let mut state = self.journal.state.lock().unwrap();
        if let Some(t) = state.active.get_mut(&self.id) {
            t.view.descriptor.cancel = policy;
            t.view.descriptor.access = Some(access.into());
            t.view.descriptor.input_digest = Some(digest);
        }
    }

    pub fn conflict_refused(&self) {
        self.journal
            .state
            .lock()
            .unwrap()
            .metrics
            .conflict_refusal_count += 1;
    }

    pub fn phase(&self, phase: Phase) {
        let mut state = self.journal.state.lock().unwrap();
        let Some(task) = state.active.get_mut(&self.id) else {
            return;
        };
        if task.view.background {
            return;
        }
        let contention = matches!(phase, Phase::Resource { .. }) && !task.clock.contended;
        task.clock.contended |= contention;
        task.clock.transition(&task.call.phase, &phase);
        task.view.phase = phase.name().to_owned();
        task.view.wait = WaitReason::from_phase(&phase);
        task.call.since = Instant::now();
        task.call.phase = phase;
        if task.view.state != TaskState::Cancelling {
            task.view.state = match task.call.phase {
                Phase::Waiting { .. } | Phase::Question | Phase::Approval | Phase::Capacity => {
                    TaskState::Waiting
                }
                _ if task.clock.admitted.is_some() => TaskState::Running,
                _ => TaskState::Queued,
            };
        }
        let event = task.view.state.event();
        if contention {
            state.metrics.resource_contention_count += 1;
        }
        self.journal.update(&mut state, &self.id, event);
    }

    pub fn handoff(&self, handle: &str, kind: TaskKind, stop: impl Fn() + Send + Sync + 'static) {
        let stop: Cancel = Arc::new(stop);
        let arrival = super::current().and_then(|runtime| {
            runtime
                .manager
                .messages
                .lock()
                .unwrap()
                .pending
                .values()
                .next()
                .copied()
        });
        let mut state = self.journal.state.lock().unwrap();
        let Some(task) = state.active.get_mut(&self.id) else {
            return;
        };
        let delay = task.clock.handed_off(&task.call.phase, arrival);
        task.visible = false;
        task.call.phase = Phase::Running;
        task.view.descriptor.kind = kind;
        task.view.descriptor.cancel = OnSteer::Cooperate;
        let cancelling = *task.cancel.borrow();
        task.view.state = if cancelling {
            TaskState::Cancelling
        } else {
            TaskState::Background
        };
        task.view.phase = "running".into();
        task.view.wait = None;
        task.view.background = true;
        task.view.handle = Some(handle.to_string());
        task.stop = Some(stop.clone());
        if kind != TaskKind::Subagent {
            state.metrics.handoff_ms.record(delay);
        }
        self.journal.update(&mut state, &self.id, "task.handed_off");
        drop(state);
        if cancelling {
            tokio::spawn(async move { stop() });
        }
    }

    pub fn cancelling(&self) {
        let mut state = self.journal.state.lock().unwrap();
        if let Some(t) = state.active.get_mut(&self.id)
            && t.view.state != TaskState::Cancelling
        {
            t.view.state = TaskState::Cancelling;
            t.cancel.send_replace(true);
            self.journal.update(&mut state, &self.id, "task.updated");
        }
    }

    pub fn finish(&self, outcome: TaskState, code: Option<i32>) {
        self.journal.terminal(
            &mut self.journal.state.lock().unwrap(),
            &self.id,
            outcome,
            code,
        );
    }

    pub(super) fn close_call(&self, returned: bool) {
        let mut state = self.journal.state.lock().unwrap();
        let Some(task) = state.active.get(&self.id) else {
            return;
        };
        if task.view.background {
            return;
        }
        let outcome = if !returned {
            TaskState::Interrupted
        } else if task.cancelled {
            TaskState::Cancelled
        } else if task.failed {
            TaskState::Failed
        } else {
            TaskState::Completed
        };
        self.journal.terminal(&mut state, &self.id, outcome, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(manager: &TaskManager, id: u64) -> Ticket {
        let task = Task {
            id,
            runtime_task: String::new(),
            call_id: format!("call_{id}"),
            tool: "read".into(),
            phase: Phase::Preparing,
            since: Instant::now(),
            parent: None,
        };
        manager.register(task, None)
    }

    #[test]
    fn bounded_history_keeps_live_calls_and_recovers_the_exact_floor() {
        let manager = TaskManager::new();
        let open = run(&manager, 1);
        for i in 2..(MAX_EVENTS as u64 + 10) {
            let ticket = run(&manager, i);
            ticket.finish(TaskState::Completed, None);
            ticket.finish(TaskState::Failed, None);
        }
        let snapshot = manager.snapshot();
        assert_eq!(snapshot.tasks.len(), MAX_FINISHED + 1);
        assert_eq!(manager.live().len(), 1);
        assert_eq!(manager.live()[0].runtime_task, open.id());
        let floor = snapshot.seq - MAX_EVENTS as u64;
        assert!(manager.replay(floor - 1).is_none());
        assert!(manager.replay(snapshot.seq + 1).is_none());
        assert!(manager.replay(snapshot.seq).unwrap().is_empty());
        let events = manager.replay(floor).unwrap();
        assert_eq!(events.len(), MAX_EVENTS);
        assert!(
            events
                .iter()
                .enumerate()
                .all(|(i, e)| e.seq == floor + 1 + i as u64)
        );
        assert!(events.iter().all(|e| e.event_type != "task.failed"));
    }

    #[test]
    fn late_cancellation_keeps_the_outcome_of_an_admitted_write() {
        let manager = TaskManager::new();
        let ticket = run(&manager, 1);
        ticket.phase(Phase::Running);
        assert_eq!(
            manager.cancel(ticket.id()).unwrap().state,
            TaskState::Cancelling
        );
        ticket.close_call(true);
        assert_eq!(
            manager.cancel(ticket.id()).unwrap().state,
            TaskState::Completed
        );
        assert_eq!(manager.metrics().tool_exec_ms.count, 1);
    }

    #[tokio::test]
    async fn a_waiter_keeps_a_terminal_event_that_left_the_window_before_its_next_poll() {
        let manager = TaskManager::new();
        let target = run(&manager, 1);
        let ids = [target.id.clone()];
        let mut waiting = Box::pin(manager.wait(&ids, WaitMode::All, Duration::from_secs(5)));
        assert!(futures::poll!(&mut waiting).is_pending());
        target.finish(TaskState::Completed, Some(7));
        for id in 2..MAX_FINISHED as u64 + 4 {
            run(&manager, id).finish(TaskState::Completed, None);
        }
        assert!(manager.cancel(target.id()).is_none());
        assert_eq!(waiting.await.unwrap().tasks[0].exit_code, Some(7));
    }

    #[tokio::test]
    async fn wait_any_and_timeout_do_not_take_or_cancel_other_handles() {
        let manager = TaskManager::new();
        let first = run(&manager, 1);
        let second = run(&manager, 2);
        let ids = [first.id.clone(), second.id.clone()];
        first.finish(TaskState::Failed, None);
        let result = manager
            .wait(&ids, WaitMode::Any, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(result.reason, "completed");
        let result = manager
            .wait(&ids, WaitMode::All, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(result.reason, "timeout");
        assert_eq!(result.tasks[1].state, TaskState::Queued);
        assert!(!*second.signal.borrow());
    }
}
