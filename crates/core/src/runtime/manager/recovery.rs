//! Restoring a session never executes tool input. A per-session advisory
//! file lock is held for the entire lifetime of this journal, so a second
//! server cannot interrupt a live session or allocate competing sequences.
use super::*;
use crate::runtime::{
    Runtime,
    store::{StoredSession, TaskStore},
    supervisor::{self, Monitor},
};
use anyhow::{Result, ensure};
use std::sync::Weak;

pub struct RecoveryManager {
    store: Arc<dyn TaskStore>,
    loaded: Mutex<HashMap<String, Weak<Journal>>>,
}

impl RecoveryManager {
    pub fn new(store: Arc<dyn TaskStore>) -> Self {
        Self {
            store,
            loaded: Mutex::default(),
        }
    }

    fn open(&self, id: &str) -> Result<Option<Arc<Journal>>> {
        let mut loaded = self.loaded.lock().unwrap();
        if let Some(journal) = loaded.get(id).and_then(Weak::upgrade) {
            return Ok(Some(journal));
        }
        let Some(saved) = self.store.load(id)? else {
            return Ok(None);
        };
        let journal = Journal::restore(id, self.store.clone(), saved)?;
        loaded.retain(|_, weak| weak.strong_count() != 0);
        loaded.insert(id.into(), Arc::downgrade(&journal));
        Ok(Some(journal))
    }

    pub fn deletion_lease(&self, id: &str) -> Result<impl Send + Sync + use<>> {
        let Some(journal) = self.open(id)? else {
            anyhow::bail!("session is open in another Harness process")
        };
        ensure!(
            journal.state.lock().unwrap().active.is_empty(),
            "a task is still using this session"
        );
        Ok(journal)
    }

    pub async fn startup(&self) -> Result<()> {
        supervisor::sweep();
        let unfinished: std::collections::HashSet<String> =
            self.store.unfinished()?.into_iter().collect();
        // Restore and verify persisted worktree leases conservatively. A
        // checkout with changes is kept and protected from the abandoned
        // sweep; nothing is merged, recreated or deleted here.
        if let Ok(leases) = self.store.worktrees() {
            for lease in leases {
                let session = lease["session_id"].as_str().unwrap_or_default();
                if let Some(updated) = crate::subagent::worktree::Worktree::recover_lease(
                    &lease,
                    unfinished.contains(session),
                ) {
                    let _ = self.store.save_worktree(&updated);
                }
            }
        }
        for id in self.store.unfinished()? {
            if let Some(_session) = self.open(&id)? {
                self.store.flush().await?;
            }
        }
        Ok(())
    }

    pub async fn flush(&self) -> Result<()> {
        self.store.flush().await
    }
}

impl Journal {
    fn restore(
        session: &str,
        store: Arc<dyn TaskStore>,
        mut saved: StoredSession,
    ) -> Result<Arc<Self>> {
        let mut state = State {
            seq: saved.seq,
            metrics: saved.metrics,
            events: saved.events.into(),
            ..Default::default()
        };
        // A truncated window never advances a client past missing events.
        if !state
            .events
            .iter()
            .rev()
            .enumerate()
            .all(|(offset, event)| {
                event.v == VERSION
                    && event.session_id == session
                    && event.seq + offset as u64 == saved.seq
            })
        {
            state.events.clear();
        }

        let journal = Arc::new(Self {
            session: session.to_owned(),
            state: Mutex::default(),
            changed: watch::channel(state.seq).0,
            store: Some(store),
            lease: Some(Arc::new(saved.lease)),
            last_shell: saved.last_shell,
            last_mcp: saved.last_mcp,
        });
        let mut monitors = Vec::new();
        for mut view in saved.tasks {
            ensure!(
                view.descriptor.session_id == session && view.seq <= saved.seq,
                "invalid runtime journal"
            );
            if !view.state.terminal() {
                let process = saved.processes.remove(view.id());
                let mut mismatch = false;
                if let Some(record) = process
                    && view.descriptor.tool == "bash"
                {
                    let service = record.service;
                    match Monitor::verify(&view, record) {
                        Ok(monitor) => {
                            let (ticket, receipt) =
                                journal.recover_process(&mut state, view, service);
                            monitors.push((monitor, ticket, receipt));
                            continue;
                        }
                        Err(_) => mismatch = true,
                    }
                }
                view.recovery = Some(
                    match view.wait {
                        _ if mismatch => "identity_unverified",
                        Some(WaitReason::Approval | WaitReason::UserQuestion) => "dropped",
                        _ if view.descriptor.kind == TaskKind::Mcp
                            || view.descriptor.tool == "ssh" =>
                        {
                            "remote_unknown"
                        }
                        _ => "review",
                    }
                    .into(),
                );
                view.elapsed_ms = view.updated_at.saturating_sub(view.descriptor.created_at);
                view.duration_ms = Some(view.elapsed_ms);
                view.seq = state.seq + 1;
                view.updated_at = now_ms();
                view.state = TaskState::Interrupted;
                view.phase = "ended".into();
                view.wait = None;
                view.error = Some("owner_exited".into());
                state.metrics.recovery_count += 1;
                state.metrics.recovered_interrupted += 1;
                journal.publish(&mut state, "task.interrupted", Some(view.clone()), None);
            }
            state.finished.push_back(view);
        }
        state.finished.make_contiguous().sort_by_key(|t| t.seq);
        while state.finished.len() > MAX_FINISHED {
            state.finished.pop_front();
        }
        *journal.state.lock().unwrap() = state;
        for (monitor, ticket, receipt) in monitors {
            tokio::spawn(monitor.watch(ticket, receipt));
        }
        Ok(journal)
    }

    fn recover_process(
        self: &Arc<Self>,
        state: &mut State,
        mut view: TaskView,
        service: bool,
    ) -> (
        Ticket,
        tokio::sync::oneshot::Receiver<crate::tools::shells::Adopted>,
    ) {
        let id = view.id().to_string();
        let stopping = view.state == TaskState::Cancelling;
        let (cancel, signal) = watch::channel(stopping);
        let (adoption, receiver) = tokio::sync::oneshot::channel();
        view.state = if stopping {
            TaskState::Cancelling
        } else {
            TaskState::Background
        };
        view.phase = "running".into();
        view.wait = None;
        view.background = true;
        view.recovery = Some("adoptable".into());
        view.descriptor.kind = if service {
            TaskKind::Service
        } else {
            TaskKind::BackgroundProcess
        };
        view.elapsed_ms = now_ms().saturating_sub(view.descriptor.created_at);
        let call = Task {
            id: 0,
            runtime_task: id.clone(),
            call_id: view.descriptor.call_id.clone().unwrap_or_default(),
            tool: view.descriptor.tool.clone(),
            parent: None,
            phase: Phase::Running,
            since: Instant::now(),
        };
        state.active.insert(
            id.clone(),
            Running {
                clock: Clock::restored(&view),
                view,
                call,
                scope: 0,
                visible: false,
                cancel,
                stop: None,
                reserved: None,
                completion: None,
                adoption: Some(adoption),
                launching: None,
                failed: false,
                cancelled: false,
            },
        );
        state.metrics.recovery_count += 1;
        self.update(state, &id, "task.recovered");
        (
            Ticket {
                id,
                journal: self.clone(),
                signal,
            },
            receiver,
        )
    }
}

impl TaskManager {
    pub(crate) fn persistent(&self) -> bool {
        self.journal.get().is_some_and(|j| j.store.is_some())
    }

    pub(crate) fn record_result(
        &self,
        child: Option<usize>,
        position: usize,
        result: &serde_json::Value,
    ) -> Result<()> {
        if let Some(journal) = self.journal.get()
            && let Some(store) = &journal.store
        {
            store.record_result(&journal.session, child, position, result)?;
        }
        Ok(())
    }

    pub fn bind(&self, recovery: &RecoveryManager, id: &str) -> Result<()> {
        let Some(journal) = recovery.open(id)? else {
            anyhow::bail!("session is open in another Harness process")
        };
        for task in journal.state.lock().unwrap().active.values_mut() {
            if task.adoption.is_some() && task.reserved.is_none() {
                task.reserved = self.executors.claim_recovered();
            }
        }
        self.executors.processes.resume_after(journal.last_shell);
        self.executors.mcp.resume_after(journal.last_mcp);
        if let Err(journal) = self.journal.set(journal) {
            ensure!(
                Arc::ptr_eq(self.journal(), &journal),
                "session already has a runtime"
            );
        }
        Ok(())
    }

    pub async fn flush(&self) -> Result<()> {
        if let Some(store) = &self.journal().store {
            store.flush().await?;
        }
        Ok(())
    }

    pub fn acknowledge(&self, id: &str) -> Result<TaskView> {
        let journal = self.journal();
        let mut state = journal.state.lock().unwrap();
        let index = state
            .finished
            .iter()
            .position(|t| t.id() == id && t.recovery.is_some())
            .ok_or_else(|| anyhow::anyhow!("no recovery action pending for this task"))?;
        if state.finished[index].recovery.as_deref() == Some("acknowledged") {
            return Ok(state.finished[index].clone());
        }
        let mut view = state.finished.remove(index).unwrap();
        view.recovery = Some("acknowledged".into());
        view.updated_at = now_ms();
        view.seq = state.seq + 1;
        state.finished.push_back(view.clone());
        journal.publish(&mut state, "task.recovered", Some(view.clone()), None);
        Ok(view)
    }
}

impl Ticket {
    pub(crate) fn close_adoption(&self) {
        let mut state = self.journal.state.lock().unwrap();
        if let Some(task) = state.active.get_mut(&self.id) {
            task.adoption.take();
        }
    }

    pub(crate) async fn flush(&self) -> Result<()> {
        if let Some(store) = &self.journal.store {
            store.flush().await?;
        }
        Ok(())
    }
}

impl Runtime {
    /// Explicitly attach a verified local process to this conversation's
    /// legacy handles and completion inbox. A passive monitor already holds
    /// the resource lease, including before a user opens this conversation.
    pub fn adopt(&self, id: &str) -> Result<TaskView> {
        let manager = self.manager();
        let journal = manager.journal();
        let identity = manager.identity();
        let mut state = journal.state.lock().unwrap();
        let task = state
            .active
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("no live process with this id"))?;
        if task.view.recovery.as_deref() == Some("adopted") {
            return Ok(task.snapshot());
        }
        ensure!(
            task.view.state == TaskState::Background,
            "process is stopping"
        );
        ensure!(
            task.adoption.is_some(),
            "process is not available for adoption"
        );
        let permit = task
            .reserved
            .take()
            .or_else(|| manager.executors.claim_recovered())
            .ok_or_else(|| anyhow::anyhow!("no background process slot available"))?;
        let send = task.adoption.take().unwrap();
        let ticket = Ticket {
            id: id.to_owned(),
            journal: journal.clone(),
            signal: task.cancel.subscribe(),
        };
        let handle = task
            .view
            .handle
            .clone()
            .filter(|_| task.view.descriptor.agent_id == identity.agent);
        let attached = self.shells.resume(
            ticket,
            handle,
            task.view.descriptor.kind == TaskKind::Service,
            task.snapshot().elapsed_ms,
            permit,
        );
        let shell = attached.shell();
        let weak = Arc::downgrade(&shell);
        ensure!(send.send(attached).is_ok(), "process monitor has stopped");
        task.stop = Some(Arc::new(move || {
            if let Some(shell) = weak.upgrade() {
                shell.kill(Some(true));
            }
        }));
        task.scope = manager.scope;
        task.view.handle = Some(shell.id.clone());
        task.view.recovery = Some("adopted".into());
        state.metrics.recovered_adopted += 1;
        journal.update(&mut state, id, "task.recovered");
        let view = state.find(id).unwrap();
        drop(state);
        manager.executors.processes.register(shell);
        self.changed();
        Ok(view)
    }
}

impl TaskManager {
    pub fn process_output(&self, id: &str) -> Result<supervisor::OutputWindow> {
        let task = self.journal().state.lock().unwrap().find(id);
        ensure!(
            task.is_some_and(|t| t.result_ref.as_deref() == Some(&format!("process:{id}"))),
            "no process output for this task"
        );
        supervisor::tail(id)
    }
}
