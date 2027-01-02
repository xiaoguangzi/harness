//! Resource guards shared by conversations and their subagents. Unknown
//! mutations own the workspace; named resources and file edits can coexist.
//! Each working directory is a workspace of its own: a subagent in a git
//! worktree changes its checkout beside the main agent and other worktrees.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

#[derive(Debug)]
pub enum Access {
    Concurrent,
    /// The workspace of the working directory the call runs in.
    Workspace,
    /// Read-only access to the workspace: runs concurrently with other readers
    /// and file edits, while still waiting for exclusive workspace mutations.
    WorkspaceRead,
    /// The workspace of the directory the harness started in, whatever the
    /// call's: for what changes things outside any working directory, such
    /// as an MCP server, which all conversations and subagents share.
    Startup,
    Resource(String),
    File(String),
}

// Give short jobs a chance to finish. Long-lived background jobs require
// an explicit wait. Never surrender a live process's protection to make
// progress on the conversation.
/// Who is asking for a resource. Identity travels with the claim so a waiter
/// in another conversation can see which session or subagent holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Requester {
    pub owner: String,
    pub session: Option<String>,
    pub task: Option<u64>,
    pub agent: Option<String>,
    pub agent_type: Option<String>,
    pub runtime_task: Option<String>,
}

impl Requester {
    pub fn new(owner: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            ..Self::default()
        }
    }
}

impl From<String> for Requester {
    fn from(owner: String) -> Self {
        Self::new(owner)
    }
}

impl From<&str> for Requester {
    fn from(owner: &str) -> Self {
        Self::new(owner)
    }
}

const BACKGROUND_PATIENCE: Duration = Duration::from_secs(1);

/// The same conflict relation drives admission, diagnostics and timeouts.
/// File changes claim *all* their resources atomically. A waiter never
/// holds a partial set, even when cancelled while spanning two worktrees.
/// Serialized only in private local process records. Recovery reuses the
/// exact canonical claims rather than resolving paths in a different cwd.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Lease(Vec<Claim>);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Claim {
    Workspace(PathBuf, bool), // exclusive when true
    Named(String),
}

impl Claim {
    fn conflict(&self, other: &Self) -> Option<String> {
        match (self, other) {
            (Self::Workspace(a, x), Self::Workspace(b, y)) if a == b && (*x || *y) => {
                Some("the workspace".into())
            }
            // Compare in both directions. A writer in another checkout may
            // register *after* this file, even if no checkout was known then.
            (Self::Workspace(root, true), Self::Named(key))
            | (Self::Named(key), Self::Workspace(root, true))
                if key
                    .strip_prefix("file:")
                    .is_some_and(|p| Path::new(p).starts_with(root)) =>
            {
                Some("the workspace".into())
            }
            (Self::Named(a), Self::Named(b)) if a == b => Some(format!("resource `{a}`")),
            _ => None,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Workspace(path, true) => format!("workspace {}", path.display()),
            Self::Workspace(path, false) => format!("workspace {} (read)", path.display()),
            Self::Named(key) => key
                .strip_prefix("file:")
                .map(|path| format!("file {path}"))
                .or_else(|| {
                    key.strip_prefix("resource:")
                        .map(|name| format!("resource {name}"))
                })
                .unwrap_or_else(|| key.clone()),
        }
    }
}

impl Access {
    fn claims(self) -> Vec<Claim> {
        let here = super::workdir::get();
        let here = here.canonicalize().unwrap_or(here);
        match self {
            Access::Concurrent => vec![],
            Access::Workspace => vec![Claim::Workspace(here, true)],
            Access::WorkspaceRead => vec![Claim::Workspace(here, false)],
            Access::Startup => vec![Claim::Workspace(
                std::env::current_dir().unwrap_or(here),
                true,
            )],
            Access::Resource(key) | Access::File(key) => {
                let mut claims = Vec::new();
                if key.starts_with("file:") {
                    claims.extend(
                        file_workspaces(&key, &here)
                            .into_iter()
                            .map(|dir| Claim::Workspace(dir, false)),
                    );
                }
                claims.push(Claim::Named(key));
                claims
            }
        }
    }
}

#[derive(Default)]
pub struct Scheduler(Arc<Queue>);

#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Default)]
struct State {
    next: u64,
    entries: Vec<Entry>,
    /// Prospective writers per workspace, by requester identity. Multiple
    /// calls of the same agent count once, so an agent never conflicts with
    /// its own intent.
    writers: std::collections::HashMap<PathBuf, std::collections::HashMap<String, usize>>,
    conflicts: std::collections::VecDeque<Conflict>,
}

#[derive(Clone, Debug)]
struct Conflict {
    at: Instant,
    dir: PathBuf,
    /// The file the stale read or refused write named; background waits have
    /// none and are never "same-file repeated conflicts".
    file: Option<PathBuf>,
    /// Requester identity: session/agent when known, else the owner.
    actor: String,
}

fn actor(requester: &Requester) -> String {
    match (&requester.session, &requester.agent) {
        (Some(session), Some(agent)) => format!("{session}/{agent}"),
        (Some(session), None) => session.clone(),
        (None, Some(agent)) => agent.clone(),
        (None, None) => requester.owner.clone(),
    }
}

/// A prospective writer is visible even before the model has emitted its
/// first tool. This signal never grants access or blocks the actual queue.
pub struct WriteIntent {
    queue: Arc<Queue>,
    dir: PathBuf,
    actor: String,
    pub conflict: Option<&'static str>,
}

impl Drop for WriteIntent {
    fn drop(&mut self) {
        let mut state = self.queue.state.lock().unwrap();
        if let Some(actors) = state.writers.get_mut(&self.dir) {
            if let Some(count) = actors.get_mut(&self.actor) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    actors.remove(&self.actor);
                }
            }
            if actors.is_empty() {
                state.writers.remove(&self.dir);
            }
        }
    }
}

fn canonical_dir() -> PathBuf {
    let dir = super::workdir::get();
    dir.canonicalize().unwrap_or(dir)
}

/// A short bounded history of failed acquisitions and stale edit checks.
/// Prefer a new checkout after repeated conflicts between different
/// requesters on the same file. One agent's own stale read does not count.
pub fn record_conflict(file: Option<&Path>, requester: &Requester) {
    let dir = canonical_dir();
    scheduler().record_conflict(dir, file.map(Path::to_owned), actor(requester));
}

pub fn reserve_writer() -> WriteIntent {
    reserve_writer_at(&canonical_dir(), Requester::new("workspace operation"))
}

/// Reserves a prospective-writer signal for an explicit checkout directory,
/// for callers whose context has no task-local working directory (or that
/// capture it before entering a worktree).
pub fn reserve_writer_at(dir: &Path, requester: Requester) -> WriteIntent {
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    scheduler().reserve_writer(canonical, requester)
}

fn claims_write_in(claim: &Claim, dir: &Path) -> bool {
    match claim {
        Claim::Workspace(root, true) => root == dir,
        Claim::Named(key) => key
            .strip_prefix("file:")
            .is_some_and(|p| Path::new(p).starts_with(dir)),
        _ => false,
    }
}

/// Whether the bounded history holds repeated conflicts on one file in
/// `dir` from at least two different requesters within the window.
fn repeated_file_conflict(conflicts: &std::collections::VecDeque<Conflict>, dir: &Path) -> bool {
    let mut by_file: std::collections::HashMap<&Path, std::collections::HashSet<&str>> =
        std::collections::HashMap::new();
    for conflict in conflicts {
        if conflict.dir != dir {
            continue;
        }
        let Some(file) = &conflict.file else {
            continue;
        };
        let actors = by_file.entry(file.as_path()).or_default();
        actors.insert(conflict.actor.as_str());
    }
    by_file.values().any(|actors| actors.len() >= 2)
}

impl Scheduler {
    fn record_conflict(&self, dir: PathBuf, file: Option<PathBuf>, actor: String) {
        let mut state = self.0.state.lock().unwrap();
        if state.conflicts.len() == 128 {
            state.conflicts.pop_front();
        }
        state.conflicts.push_back(Conflict {
            at: Instant::now(),
            dir,
            file,
            actor,
        });
    }

    fn reserve_writer(&self, dir: PathBuf, requester: Requester) -> WriteIntent {
        let me = actor(&requester);
        let mut state = self.0.state.lock().unwrap();
        state
            .conflicts
            .retain(|conflict| conflict.at.elapsed() < Duration::from_secs(30));
        let parallel = state
            .writers
            .get(&dir)
            .is_some_and(|actors| actors.keys().any(|actor| actor != &me));
        let active = state.entries.iter().any(|entry| {
            actor(&entry.requester) != me
                && entry
                    .claims
                    .iter()
                    .any(|claim| claims_write_in(claim, &dir))
        });
        let conflict = if parallel {
            Some("parallel_writer")
        } else if active {
            Some("active_write")
        } else if repeated_file_conflict(&state.conflicts, &dir) {
            Some("repeated_conflict")
        } else {
            None
        };
        *state
            .writers
            .entry(dir.clone())
            .or_default()
            .entry(me.clone())
            .or_default() += 1;
        WriteIntent {
            queue: self.0.clone(),
            dir,
            actor: me,
            conflict,
        }
    }
}

struct Entry {
    id: u64,
    claims: Vec<Claim>,
    requester: Requester,
    running: bool,
    background: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocker {
    pub resource: String,
    pub owner: String,
    pub session: Option<String>,
    pub task: Option<u64>,
    pub agent: Option<String>,
    pub agent_type: Option<String>,
    pub runtime_task: Option<String>,
    pub background: Option<String>,
    pub queued: bool,
}

impl Blocker {
    /// The holder as one readable line: call label plus session, task and
    /// subagent when known.
    pub fn holder(&self) -> String {
        let mut text = self.owner.clone();
        if let Some(session) = &self.session {
            text.push_str(&format!(" · session {session}"));
        }
        if let Some(task) = self.task {
            text.push_str(&format!(" · task {task}"));
        }
        if let Some(agent) = &self.agent {
            match &self.agent_type {
                Some(kind) if agent != "main" => {
                    text.push_str(&format!(" · subagent {agent} ({kind})"))
                }
                _ => text.push_str(&format!(" · agent {agent}")),
            }
        }
        text
    }
}

/// One scheduler entry as seen from outside: who holds or waits for what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceStatus {
    pub id: u64,
    pub resources: Vec<String>,
    pub owner: String,
    pub session: Option<String>,
    pub task: Option<u64>,
    pub agent: Option<String>,
    pub agent_type: Option<String>,
    pub runtime_task: Option<String>,
    pub background: Option<String>,
    pub running: bool,
}

/// A ticket is first a place in line and then a grant. Its lifetime is
/// independent of the future that submitted the request.
pub struct Guard(Option<(Arc<Queue>, u64)>);

impl Guard {
    pub fn lease(&self) -> Option<Lease> {
        let (queue, id) = self.0.as_ref()?;
        let state = queue.state.lock().unwrap();
        let entry = state
            .entries
            .iter()
            .find(|entry| entry.id == *id && entry.running)?;
        Some(Lease(entry.claims.clone()))
    }

    pub fn held_in_background(&mut self, label: String) {
        let Some((queue, id)) = &self.0 else { return };
        let mut state = queue.state.lock().unwrap();
        let entry = state.entries.iter_mut().find(|e| e.id == *id).unwrap();
        entry.background = Some(label);
        drop(state);
        queue.changed.notify_waiters();
    }

    fn try_enter(&self) -> Option<Blocker> {
        let (queue, id) = self.0.as_ref()?;
        let mut state = queue.state.lock().unwrap();
        let position = state.entries.iter().position(|e| e.id == *id).unwrap();
        let me = &state.entries[position];
        // FIFO only among incompatible requests. A queued writer prevents
        // writer starvation, but independent resources can pass it.
        let mut blocked = None;
        for entry in &state.entries[..position] {
            if let Some(resource) = me
                .claims
                .iter()
                .find_map(|c| entry.claims.iter().find_map(|other| c.conflict(other)))
            {
                let blocker = Blocker {
                    resource,
                    owner: entry.requester.owner.clone(),
                    session: entry.requester.session.clone(),
                    task: entry.requester.task,
                    agent: entry.requester.agent.clone(),
                    agent_type: entry.requester.agent_type.clone(),
                    runtime_task: entry.requester.runtime_task.clone(),
                    background: entry.background.clone(),
                    queued: !entry.running,
                };
                if blocker.background.is_some() {
                    return Some(blocker);
                }
                blocked.get_or_insert(blocker);
            }
        }
        if blocked.is_none() {
            state.entries[position].running = true;
            drop(state);
            queue.changed.notify_waiters();
        }
        blocked
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some((queue, id)) = self.0.take() {
            queue
                .state
                .lock()
                .unwrap()
                .entries
                .retain(|entry| entry.id != id);
            queue.changed.notify_waiters();
        }
    }
}

/// Declare both the caller and the target checkout for diagnostics. The
/// symmetric file/Workspace relation also protects non-git workspace roots.
fn file_workspaces(key: &str, here: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![here.to_path_buf()];
    let file = Path::new(key.strip_prefix("file:").unwrap_or(key));
    if let Ok(start) = std::env::current_dir()
        && start != here
        && (file.starts_with(&start) || start.canonicalize().is_ok_and(|s| file.starts_with(s)))
    {
        dirs.push(start);
    }
    if !file.starts_with(here)
        && let Some(root) = file.ancestors().skip(1).find(|p| p.join(".git").exists())
        && !dirs.iter().any(|dir| dir == root)
    {
        dirs.push(root.to_owned());
    }
    dirs
}

impl Scheduler {
    fn submit(&self, access: Access, requester: Requester) -> Guard {
        self.register(access.claims(), requester, None)
    }

    fn register(
        &self,
        claims: Vec<Claim>,
        requester: Requester,
        background: Option<String>,
    ) -> Guard {
        if claims.is_empty() {
            return Guard(None);
        }
        let mut state = self.0.state.lock().unwrap();
        let id = state.next;
        state.next += 1;
        state.entries.push(Entry {
            id,
            claims,
            requester,
            running: background.is_some(),
            background,
        });
        Guard(Some((self.0.clone(), id)))
    }

    pub async fn acquire(&self, access: Access) -> Guard {
        self.wait(access, Requester::new("workspace operation"), None, |_| {})
            .await
            .unwrap()
    }

    /// The requester that holds this ticket, for recording a conflict
    /// without keeping an owned actor string across the wait.
    fn actor_of(&self, guard: &Guard) -> Option<String> {
        let (queue, id) = guard.0.as_ref()?;
        let state = queue.state.lock().unwrap();
        state
            .entries
            .iter()
            .find(|entry| entry.id == *id)
            .map(|entry| actor(&entry.requester))
    }

    pub async fn acquire_within(
        &self,
        access: Access,
        patience: Duration,
    ) -> Result<Guard, String> {
        self.wait(
            access,
            Requester::new("workspace operation"),
            Some(patience),
            |_| {},
        )
        .await
    }

    async fn wait(
        &self,
        access: Access,
        requester: Requester,
        patience: Option<Duration>,
        mut observe: impl FnMut(&Blocker),
    ) -> Result<Guard, String> {
        let guard = self.submit(access, requester);
        let mut deadline = None;
        let mut last = None;
        loop {
            // Register first so release or foreground -> background cannot
            // race with observing the owner. No polling or timers on idle waits.
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let Some(blocker) = guard.try_enter() else {
                return Ok(guard);
            };
            if last.as_ref() != Some(&blocker) {
                observe(&blocker);
                last = Some(blocker.clone());
                // Patience belongs to one background owner. When another
                // blocker takes its place, the new owner gets its own grace
                // period instead of inheriting an almost-expired deadline.
                deadline = None;
            }
            if let (Some(background), Some(patience)) = (&blocker.background, patience) {
                let end = *deadline.get_or_insert_with(|| Instant::now() + patience);
                if Instant::now() >= end {
                    if let Some(requester) = self.actor_of(&guard) {
                        self.record_conflict(canonical_dir(), None, requester);
                    }
                    if background.starts_with("mcp_") {
                        return Err(format!(
                            "Not run: {} is held by background MCP task {background} ({}). Wait for a confirmed remote result before retrying. A cancellation request alone does not release the resource.",
                            blocker.resource,
                            blocker.holder()
                        ));
                    }
                    return Err(format!(
                        "Not run: {} is held by background command {background} ({}). Do independent work. \
                         If it belongs to this conversation, use wait_tasks for its result or kill_shell to stop it. \
                         Do not retry while it holds the resource or bypass this conflict with a different resource.",
                        blocker.resource,
                        blocker.holder()
                    ));
                }
                let _ = tokio::time::timeout_at(end, changed).await;
            } else {
                deadline = None;
                changed.await;
            }
        }
    }

    /// Every held and queued claim, in submission order, for cross-session
    /// diagnostics.
    pub fn snapshot(&self) -> Vec<ResourceStatus> {
        let state = self.0.state.lock().unwrap();
        state
            .entries
            .iter()
            .map(|entry| ResourceStatus {
                id: entry.id,
                resources: entry.claims.iter().map(Claim::describe).collect(),
                owner: entry.requester.owner.clone(),
                session: entry.requester.session.clone(),
                task: entry.requester.task,
                agent: entry.requester.agent.clone(),
                agent_type: entry.requester.agent_type.clone(),
                runtime_task: entry.requester.runtime_task.clone(),
                background: entry.background.clone(),
                running: entry.running,
            })
            .collect()
    }
}

fn scheduler() -> &'static Scheduler {
    static SCHEDULER: OnceLock<Scheduler> = OnceLock::new();
    SCHEDULER.get_or_init(Scheduler::default)
}

/// An already running executor must retain ownership before the server
/// advertises readiness. It never waits behind a newly submitted writer.
pub fn restore(lease: Lease, requester: Requester, handle: String) -> Guard {
    scheduler().register(lease.0, requester, Some(handle))
}

pub async fn acquire(access: Access) -> Result<Guard, String> {
    scheduler()
        .acquire_within(access, BACKGROUND_PATIENCE)
        .await
}

pub async fn acquire_observed(
    access: Access,
    owner: impl Into<Requester>,
    observe: impl FnMut(&Blocker),
) -> Result<Guard, String> {
    scheduler()
        .wait(access, owner.into(), Some(BACKGROUND_PATIENCE), observe)
        .await
}

/// Cross-session view of every held and queued resource claim.
pub fn snapshot() -> Vec<ResourceStatus> {
    scheduler().snapshot()
}

/// A change of the file `input` names, the path resolved against the
/// working directory the calling task works in.
pub fn file_access(input: &serde_json::Value) -> Access {
    let Some(path) = input["path"].as_str() else {
        return Access::Workspace;
    };
    let resolved = super::workdir::resolve(path);
    let path = Path::new(&resolved);
    // Resolve the deepest existing prefix, including symlinks, even when
    // write will create several parent directories. Never turn an alias
    // through a missing suffix into a different scheduler key.
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut canonical = absolute.clone();
    for ancestor in absolute.ancestors() {
        if let Ok(prefix) = ancestor.canonicalize() {
            canonical = prefix;
            for part in absolute.strip_prefix(ancestor).unwrap().components() {
                match part {
                    std::path::Component::ParentDir => {
                        canonical.pop();
                    }
                    std::path::Component::Normal(name) => canonical.push(name),
                    _ => {}
                }
            }
            break;
        }
    }
    Access::File(format!("file:{}", canonical.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn sched() -> Scheduler {
        Scheduler::default()
    }

    /// Paths used only as resource keys; nothing is created on disk.
    fn test_dir(name: &str) -> PathBuf {
        PathBuf::from(format!("/harness-sched-test/{}-{name}", std::process::id()))
    }

    fn with_dir<R>(dir: Option<&Path>, f: impl FnOnce() -> R) -> R {
        crate::workdir::sync(dir.map(Path::to_path_buf), f)
    }

    fn submit_at(s: &Scheduler, dir: Option<&Path>, access: Access, owner: &str) -> Guard {
        with_dir(dir, || s.submit(access, Requester::new(owner)))
    }

    fn queued_len(s: &Scheduler) -> usize {
        s.0.state.lock().unwrap().entries.len()
    }

    async fn yield_until(mut condition: impl FnMut() -> bool) {
        for _ in 0..1_000 {
            if condition() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("condition not reached");
    }

    #[test]
    fn writer_intents_are_atomic_scoped_and_do_not_grant_access() {
        let scheduler = sched();
        let root = test_dir("intents");
        let other = test_dir("isolated");
        let a = || Requester::new("agent-a");
        let b = || Requester::new("agent-b");
        let first = scheduler.reserve_writer(root.clone(), a());
        assert!(first.conflict.is_none());
        assert_eq!(
            scheduler.reserve_writer(root.clone(), a()).conflict,
            None,
            "concurrent intents of one agent do not conflict with themselves"
        );
        assert_eq!(
            scheduler.reserve_writer(root.clone(), b()).conflict,
            Some("parallel_writer")
        );
        assert!(scheduler.reserve_writer(other, b()).conflict.is_none());
        assert_eq!(queued_len(&scheduler), 0);
        drop(first);
        let guard = submit_at(&scheduler, Some(&root), Access::Workspace, "compiler");
        assert_eq!(
            scheduler.reserve_writer(root.clone(), a()).conflict,
            Some("active_write")
        );
        drop(guard);
        // Same agent's own repeated stale edit on one file is not contention.
        scheduler.record_conflict(root.clone(), Some(root.join("a")), actor(&a()));
        scheduler.record_conflict(root.clone(), Some(root.join("a")), actor(&a()));
        assert!(
            scheduler
                .reserve_writer(root.clone(), a())
                .conflict
                .is_none()
        );
        // Background waits carry no file and never count as repeated file conflict.
        scheduler.record_conflict(root.clone(), None, actor(&a()));
        scheduler.record_conflict(root.clone(), None, actor(&b()));
        assert!(
            scheduler
                .reserve_writer(root.clone(), a())
                .conflict
                .is_none()
        );
        // Conflicts from two different requesters on the same file do.
        scheduler.record_conflict(root.clone(), Some(root.join("b")), actor(&a()));
        assert!(
            scheduler
                .reserve_writer(root.clone(), b())
                .conflict
                .is_none()
        );
        scheduler.record_conflict(root.clone(), Some(root.join("b")), actor(&b()));
        assert_eq!(
            scheduler.reserve_writer(root, b()).conflict,
            Some("repeated_conflict")
        );
    }

    #[test]
    fn concurrent_access_never_queues() {
        let s = sched();
        let a = submit_at(&s, None, Access::Concurrent, "a");
        let b = submit_at(&s, None, Access::Concurrent, "b");
        assert!(a.try_enter().is_none());
        assert!(b.try_enter().is_none());
        assert_eq!(queued_len(&s), 0);
        drop((a, b));
    }

    #[test]
    fn exclusive_workspace_serializes_in_fifo_order() {
        let s = sched();
        let dir = test_dir("exclusive");
        let g1 = submit_at(&s, Some(&dir), Access::Workspace, "agent-a");
        assert!(g1.try_enter().is_none());

        let g2 = submit_at(&s, Some(&dir), Access::Workspace, "agent-b");
        assert_eq!(
            g2.try_enter().expect("queued behind running writer"),
            Blocker {
                resource: "the workspace".into(),
                owner: "agent-a".into(),
                session: None,
                task: None,
                agent: None,
                agent_type: None,
                runtime_task: None,
                background: None,
                queued: false,
            }
        );

        let g3 = submit_at(&s, Some(&dir), Access::Workspace, "agent-c");
        assert_eq!(g3.try_enter().unwrap().owner, "agent-a");

        drop(g1);
        assert!(g2.try_enter().is_none(), "second writer enters first");
        let blocker = g3.try_enter().expect("third writer still waits");
        assert_eq!(blocker.owner, "agent-b");
        assert!(!blocker.queued);

        drop(g2);
        assert!(g3.try_enter().is_none());
        drop(g3);
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn readers_coexist_and_a_queued_writer_prevents_reader_starvation() {
        let s = sched();
        let dir = test_dir("reads");
        let r1 = submit_at(&s, Some(&dir), Access::WorkspaceRead, "reader-1");
        let r2 = submit_at(&s, Some(&dir), Access::WorkspaceRead, "reader-2");
        assert!(r1.try_enter().is_none());
        assert!(r2.try_enter().is_none());

        let writer = submit_at(&s, Some(&dir), Access::Workspace, "writer");
        let blocker = writer.try_enter().expect("writer waits for readers");
        assert_eq!(blocker.resource, "the workspace");
        assert_eq!(blocker.owner, "reader-1");
        assert!(!blocker.queued);

        // New readers line up behind the queued writer instead of passing it.
        let r3 = submit_at(&s, Some(&dir), Access::WorkspaceRead, "reader-3");
        let blocker = r3.try_enter().expect("reader waits behind queued writer");
        assert_eq!(blocker.owner, "writer");
        assert!(blocker.queued);
        let r4 = submit_at(&s, Some(&dir), Access::WorkspaceRead, "reader-4");
        let blocker = r4.try_enter().expect("every later reader waits too");
        assert_eq!(blocker.owner, "writer");
        assert!(blocker.queued);

        drop(r1);
        assert_eq!(writer.try_enter().unwrap().owner, "reader-2");
        drop(r2);
        assert!(writer.try_enter().is_none());
        assert_eq!(r3.try_enter().unwrap().owner, "writer");
        assert!(!r3.try_enter().unwrap().queued);
        assert_eq!(r4.try_enter().unwrap().owner, "writer");

        drop(writer);
        assert!(r3.try_enter().is_none());
        assert!(
            r4.try_enter().is_none(),
            "readers resume together after the writer"
        );
        drop(r3);
        assert!(r4.try_enter().is_none());
        drop(r4);
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn independent_requests_pass_a_queued_writer() {
        let s = sched();
        let dir_a = test_dir("indep-a");
        let dir_b = test_dir("indep-b");
        let holder = submit_at(&s, Some(&dir_a), Access::Workspace, "holder");
        assert!(holder.try_enter().is_none());
        let writer = submit_at(&s, Some(&dir_a), Access::Workspace, "writer");
        assert!(writer.try_enter().is_some());

        let other_worktree = submit_at(&s, Some(&dir_b), Access::Workspace, "other-worktree");
        assert!(other_worktree.try_enter().is_none());
        let named = submit_at(&s, Some(&dir_a), Access::Resource("db".into()), "db");
        assert!(named.try_enter().is_none());
        let concurrent = submit_at(&s, Some(&dir_a), Access::Concurrent, "free");
        assert!(concurrent.try_enter().is_none());

        let file_in_a = submit_at(
            &s,
            Some(&dir_a),
            Access::File(format!("file:{}/x.txt", dir_a.display())),
            "file",
        );
        let blocker = file_in_a
            .try_enter()
            .expect("file edit claims its worktree");
        assert_eq!(blocker.owner, "holder");
        assert!(writer.try_enter().is_some(), "queued writer still waits");

        drop(holder);
        assert!(writer.try_enter().is_none());
        drop((writer, other_worktree, named, concurrent, file_in_a));
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn named_resources_serialize_same_key_only() {
        let s = sched();
        let dir = test_dir("named");
        let db = submit_at(&s, Some(&dir), Access::Resource("db".into()), "agent-a");
        assert!(db.try_enter().is_none());
        let db2 = submit_at(&s, Some(&dir), Access::Resource("db".into()), "agent-b");
        assert_eq!(
            db2.try_enter().expect("same resource waits"),
            Blocker {
                resource: "resource `db`".into(),
                owner: "agent-a".into(),
                session: None,
                task: None,
                agent: None,
                agent_type: None,
                runtime_task: None,
                background: None,
                queued: false,
            }
        );
        let cache = submit_at(&s, Some(&dir), Access::Resource("cache".into()), "agent-c");
        assert!(
            cache.try_enter().is_none(),
            "different named resource is independent"
        );
        let concurrent = submit_at(&s, Some(&dir), Access::Concurrent, "free");
        assert!(concurrent.try_enter().is_none());

        drop(db);
        assert!(db2.try_enter().is_none());
        drop(db2);
        assert_eq!(queued_len(&s), 1);
        drop((cache, concurrent));
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn file_edits_serialize_per_file_and_coexist_with_reads() {
        let s = sched();
        let dir = test_dir("files");
        let f1 = format!("file:{}/one.txt", dir.display());
        let f2 = format!("file:{}/two.txt", dir.display());

        let read = submit_at(&s, Some(&dir), Access::WorkspaceRead, "reader");
        assert!(read.try_enter().is_none());
        let a = submit_at(&s, Some(&dir), Access::File(f1.clone()), "edit-a");
        assert!(a.try_enter().is_none(), "file edit coexists with reads");
        let b = submit_at(&s, Some(&dir), Access::File(f2.clone()), "edit-b");
        assert!(b.try_enter().is_none(), "different files edit concurrently");

        let a2 = submit_at(&s, Some(&dir), Access::File(f1.clone()), "edit-a2");
        let blocker = a2.try_enter().expect("same file serialized");
        assert_eq!(blocker.resource, format!("resource `{f1}`"));
        assert_eq!(blocker.owner, "edit-a");
        assert!(!blocker.queued);

        let writer = submit_at(&s, Some(&dir), Access::Workspace, "writer");
        let blocker = writer
            .try_enter()
            .expect("workspace writer waits for file edits");
        assert_eq!(blocker.owner, "reader");

        drop(read);
        assert_eq!(writer.try_enter().unwrap().owner, "edit-a");
        drop((a, b));
        assert!(
            a2.try_enter().is_none(),
            "queued edit keeps FIFO before writer"
        );
        let blocker = writer
            .try_enter()
            .expect("writer waits for the running edit");
        assert_eq!(blocker.owner, "edit-a2");
        assert!(!blocker.queued);
        drop(a2);
        assert!(writer.try_enter().is_none());
        drop(writer);
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn worktrees_have_independent_workspaces() {
        let s = sched();
        let dir_a = test_dir("wt-a");
        let dir_b = test_dir("wt-b");
        let wa = submit_at(&s, Some(&dir_a), Access::Workspace, "agent-a");
        assert!(wa.try_enter().is_none());
        let wb = submit_at(&s, Some(&dir_b), Access::Workspace, "agent-b");
        assert!(
            wb.try_enter().is_none(),
            "writers in different worktrees do not conflict"
        );

        let rb = submit_at(&s, Some(&dir_b), Access::WorkspaceRead, "reader-b");
        let blocker = rb.try_enter().expect("writer in B blocks readers in B");
        assert_eq!(blocker.owner, "agent-b");
        let ra = submit_at(&s, Some(&dir_a), Access::WorkspaceRead, "reader-a");
        assert_eq!(ra.try_enter().unwrap().owner, "agent-a");

        drop(wa);
        assert!(ra.try_enter().is_none());
        drop((wb, ra, rb));
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn worktree_file_edit_claims_main_checkout_workspace() {
        let cwd = std::env::current_dir().unwrap();
        let worktree = test_dir("wt-file");
        let main_file = cwd.join("scheduling-test-main-file.txt");
        let key = format!("file:{}", main_file.display());
        let s = sched();

        let main_writer = submit_at(&s, Some(&cwd), Access::Workspace, "main-agent");
        assert!(main_writer.try_enter().is_none());

        let edit = submit_at(&s, Some(&worktree), Access::File(key.clone()), "subagent");
        let blocker = edit
            .try_enter()
            .expect("main writer blocks worktree edit of a main checkout file");
        assert_eq!(blocker.resource, "the workspace");
        assert_eq!(blocker.owner, "main-agent");

        // The queued edit already reserves its own worktree as a reader.
        let wt_writer = submit_at(&s, Some(&worktree), Access::Workspace, "wt-writer");
        let blocker = wt_writer
            .try_enter()
            .expect("worktree writer waits behind queued edit");
        assert_eq!(blocker.owner, "subagent");
        assert!(blocker.queued);

        let main_reader = submit_at(&s, Some(&cwd), Access::WorkspaceRead, "main-reader");
        assert_eq!(main_reader.try_enter().unwrap().owner, "main-agent");

        // Cancelling the edit releases both claims.
        drop(edit);
        assert!(wt_writer.try_enter().is_none());
        drop(wt_writer);
        drop(main_writer);
        assert!(main_reader.try_enter().is_none());

        // A file edit coexists with main-checkout reads, and a later exclusive
        // writer waits for both.
        let edit2 = submit_at(&s, Some(&worktree), Access::File(key), "subagent-2");
        assert!(edit2.try_enter().is_none());
        let main_writer2 = submit_at(&s, Some(&cwd), Access::Workspace, "main-agent-2");
        assert_eq!(main_writer2.try_enter().unwrap().owner, "main-reader");
        drop(main_reader);
        assert_eq!(main_writer2.try_enter().unwrap().owner, "subagent-2");
        drop(edit2);
        assert!(main_writer2.try_enter().is_none());
        drop(main_writer2);
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn worktree_edit_of_local_file_does_not_claim_main_checkout() {
        let cwd = std::env::current_dir().unwrap();
        let worktree = test_dir("local-wt");
        let local_file = worktree.join("src/lib.rs");
        let s = sched();

        let main_writer = submit_at(&s, Some(&cwd), Access::Workspace, "main");
        assert!(main_writer.try_enter().is_none());

        let edit = submit_at(
            &s,
            Some(&worktree),
            Access::File(format!("file:{}", local_file.display())),
            "subagent",
        );
        assert!(
            edit.try_enter().is_none(),
            "a file in the subagent's own worktree does not claim the main checkout"
        );
        let wt_writer = submit_at(&s, Some(&worktree), Access::Workspace, "wt-writer");
        let blocker = wt_writer
            .try_enter()
            .expect("edit still claims its own worktree as a reader");
        assert_eq!(blocker.owner, "subagent");
        assert!(!blocker.queued);

        drop(edit);
        assert!(wt_writer.try_enter().is_none());
        drop((wt_writer, main_writer));
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn startup_access_shares_the_process_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        let other = test_dir("startup-other");
        let s = sched();

        // Startup ignores the caller's workdir and claims the process cwd.
        let startup = submit_at(&s, Some(&other), Access::Startup, "mcp");
        assert!(startup.try_enter().is_none());

        let same_dir_writer = submit_at(&s, Some(&cwd), Access::Workspace, "main");
        assert_eq!(same_dir_writer.try_enter().unwrap().owner, "mcp");
        let same_dir_reader = submit_at(&s, Some(&cwd), Access::WorkspaceRead, "reader");
        assert_eq!(same_dir_reader.try_enter().unwrap().owner, "mcp");
        let other_writer = submit_at(&s, Some(&other), Access::Workspace, "other");
        assert!(
            other_writer.try_enter().is_none(),
            "another worktree is unaffected"
        );
        let concurrent = submit_at(&s, Some(&cwd), Access::Concurrent, "free");
        assert!(concurrent.try_enter().is_none());

        let main_file = cwd.join("startup-test-file.txt");
        let file_edit = submit_at(
            &s,
            Some(&other),
            Access::File(format!("file:{}", main_file.display())),
            "subagent",
        );
        assert_eq!(file_edit.try_enter().unwrap().owner, "mcp");

        drop(startup);
        assert!(same_dir_writer.try_enter().is_none());
        assert_eq!(same_dir_reader.try_enter().unwrap().owner, "main");
        assert_eq!(file_edit.try_enter().unwrap().owner, "main");
        drop(same_dir_writer);
        assert!(same_dir_reader.try_enter().is_none());
        assert_eq!(file_edit.try_enter().unwrap().owner, "other");
        drop(other_writer);
        assert!(file_edit.try_enter().is_none());
        drop((same_dir_reader, file_edit, concurrent));
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn sibling_checkout_writes_conflict_in_either_submission_order() {
        let s = sched();
        let a = test_dir("first");
        let b = test_dir("second");
        let other = test_dir("second-other");
        let edit = || {
            submit_at(
                &s,
                Some(&a),
                Access::File(format!("file:{}/new/src.rs", b.display())),
                "edit",
            )
        };
        let writer = || submit_at(&s, Some(&b), Access::Workspace, "build");
        let independent = submit_at(&s, Some(&other), Access::Workspace, "other");
        assert!(independent.try_enter().is_none());
        let first = edit();
        assert!(first.try_enter().is_none());
        let second = writer();
        assert_eq!(second.try_enter().unwrap().owner, "edit");
        drop(first);
        assert!(second.try_enter().is_none());
        let third = edit();
        assert_eq!(third.try_enter().unwrap().owner, "build");
        drop(second);
        assert!(third.try_enter().is_none());
    }

    #[test]
    fn multi_resource_file_claim_is_atomic() {
        let s = sched();
        let dir_a = test_dir("atomic-a");
        let dir_b = test_dir("atomic-b");
        let file = format!("file:{}/shared.txt", dir_b.display());

        // The holder claims the named file from another worktree, without
        // claiming dir_a as a workspace.
        let holder = submit_at(&s, Some(&dir_b), Access::File(file.clone()), "edit-1");
        assert!(holder.try_enter().is_none());

        let queued = submit_at(&s, Some(&dir_a), Access::File(file.clone()), "edit-2");
        assert_eq!(queued.try_enter().unwrap().owner, "edit-1");

        // A reader is compatible with both file edits and passes.
        let reader = submit_at(&s, Some(&dir_a), Access::WorkspaceRead, "reader");
        assert!(reader.try_enter().is_none());

        // edit-2 waits on the named file, but its queued request already
        // claims dir_a as a reader, so an exclusive writer queues behind it.
        let writer = submit_at(&s, Some(&dir_a), Access::Workspace, "writer");
        assert_eq!(
            writer
                .try_enter()
                .expect("writer waits behind queued file edit"),
            Blocker {
                resource: "the workspace".into(),
                owner: "edit-2".into(),
                session: None,
                task: None,
                agent: None,
                agent_type: None,
                runtime_task: None,
                background: None,
                queued: true,
            }
        );

        drop(holder);
        assert!(queued.try_enter().is_none());
        let blocker = writer
            .try_enter()
            .expect("running edit holds the workspace read");
        assert_eq!(blocker.owner, "edit-2");
        assert!(!blocker.queued);
        drop(queued);
        assert_eq!(writer.try_enter().unwrap().owner, "reader");
        drop(reader);
        assert!(writer.try_enter().is_none());
        drop(writer);
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn blocker_reports_queued_waiter_when_running_owners_are_compatible() {
        let s = sched();
        let dir_a = test_dir("attr-a");
        let dir_b = test_dir("attr-b");
        let file = format!("file:{}/attr.txt", dir_b.display());

        let holder = submit_at(&s, Some(&dir_b), Access::File(file.clone()), "holder");
        assert!(holder.try_enter().is_none());

        let middle = submit_at(&s, Some(&dir_a), Access::File(file), "middle");
        let blocker = middle.try_enter().expect("blocked on the same named file");
        assert_eq!(blocker.owner, "holder");
        assert!(!blocker.queued);

        let writer = submit_at(&s, Some(&dir_a), Access::Workspace, "writer");
        assert_eq!(
            writer
                .try_enter()
                .expect("blocked by the queued middle edit"),
            Blocker {
                resource: "the workspace".into(),
                owner: "middle".into(),
                session: None,
                task: None,
                agent: None,
                agent_type: None,
                runtime_task: None,
                background: None,
                queued: true,
            }
        );
        drop((holder, middle, writer));
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn cancelling_waiters_removes_them_without_leaking_claims() {
        let s = sched();
        let dir = test_dir("cancel");
        let holder = submit_at(&s, Some(&dir), Access::Workspace, "holder");
        assert!(holder.try_enter().is_none());
        let w1 = submit_at(&s, Some(&dir), Access::Workspace, "w1");
        let w2 = submit_at(&s, Some(&dir), Access::Workspace, "w2");
        let w3 = submit_at(&s, Some(&dir), Access::Workspace, "w3");
        for waiter in [&w1, &w2, &w3] {
            assert!(waiter.try_enter().is_some());
        }
        assert_eq!(queued_len(&s), 4);

        drop(w1);
        drop(w2);
        assert_eq!(queued_len(&s), 2);
        drop(holder);
        assert!(w3.try_enter().is_none(), "last remaining waiter enters");
        drop(w3);
        assert_eq!(queued_len(&s), 0);

        let fresh = submit_at(&s, Some(&dir), Access::Workspace, "fresh");
        assert!(
            fresh.try_enter().is_none(),
            "no stale entry blocks new work"
        );
    }

    #[test]
    fn cancelling_multi_worktree_file_waiter_releases_both_claims() {
        let cwd = std::env::current_dir().unwrap();
        let worktree = test_dir("cancel-wt");
        let file = format!("file:{}", cwd.join("scheduling-cancel.txt").display());
        let s = sched();

        let wt_holder = submit_at(&s, Some(&worktree), Access::Workspace, "wt-holder");
        assert!(wt_holder.try_enter().is_none());

        let file_waiter = submit_at(&s, Some(&worktree), Access::File(file.clone()), "subagent");
        let blocker = file_waiter
            .try_enter()
            .expect("file edit waits for its worktree writer");
        assert_eq!(blocker.resource, "the workspace");
        assert_eq!(blocker.owner, "wt-holder");

        let main_writer = submit_at(&s, Some(&cwd), Access::Workspace, "main");
        let blocker = main_writer
            .try_enter()
            .expect("queued file edit already claims the main checkout as a reader");
        assert_eq!(blocker.owner, "subagent");
        assert!(blocker.queued);

        drop(file_waiter);
        assert_eq!(queued_len(&s), 2);
        assert!(
            main_writer.try_enter().is_none(),
            "cancelled waiter leaked no main-checkout claim"
        );

        let wt_writer = submit_at(&s, Some(&worktree), Access::Workspace, "wt-writer");
        let blocker = wt_writer.try_enter().expect("wt-holder still runs");
        assert_eq!(blocker.owner, "wt-holder");
        assert!(!blocker.queued);
        drop(wt_holder);
        assert!(wt_writer.try_enter().is_none());
        drop(wt_writer);

        let edit_again = submit_at(&s, Some(&worktree), Access::File(file), "subagent-2");
        let blocker = edit_again
            .try_enter()
            .expect("main writer holds the checkout");
        assert_eq!(blocker.owner, "main");
        assert!(!blocker.queued);
        drop(main_writer);
        assert!(edit_again.try_enter().is_none());
        drop(edit_again);
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn background_label_is_reported_and_cannot_be_bypassed() {
        let s = sched();
        let mut holder = submit_at(&s, None, Access::Resource("db".into()), "agent-a");
        assert!(holder.try_enter().is_none());
        holder.held_in_background("bash-1".into());

        let waiter = submit_at(&s, None, Access::Resource("db".into()), "agent-b");
        assert_eq!(
            waiter
                .try_enter()
                .expect("background command holds the resource"),
            Blocker {
                resource: "resource `db`".into(),
                owner: "agent-a".into(),
                session: None,
                task: None,
                agent: None,
                agent_type: None,
                runtime_task: None,
                background: Some("bash-1".into()),
                queued: false,
            }
        );

        let behind = submit_at(&s, None, Access::Resource("db".into()), "agent-c");
        let blocker = behind.try_enter().expect("still blocked");
        assert_eq!(blocker.owner, "agent-a");
        assert_eq!(blocker.background.as_deref(), Some("bash-1"));

        let independent = submit_at(&s, None, Access::Resource("cache".into()), "agent-d");
        assert!(
            independent.try_enter().is_none(),
            "independent work proceeds"
        );

        drop(holder);
        assert!(waiter.try_enter().is_none());
        let blocker = behind.try_enter().expect("next waiter runs first");
        assert_eq!(blocker.owner, "agent-b");
        assert!(!blocker.queued);
        drop((waiter, behind, independent));
        assert_eq!(queued_len(&s), 0);
    }

    #[test]
    fn concurrent_guard_ignores_background_label() {
        let s = sched();
        let mut guard = submit_at(&s, None, Access::Concurrent, "free");
        guard.held_in_background("noop".into());
        assert_eq!(queued_len(&s), 0);
    }

    #[tokio::test]
    async fn background_blocker_times_out_with_owner_and_guidance() {
        let s = sched();
        let mut holder = s
            .wait(
                Access::Resource("db".into()),
                "agent-a".into(),
                None,
                |_| {},
            )
            .await
            .unwrap();
        holder.held_in_background("bash-42".into());

        let err = s
            .wait(
                Access::Resource("db".into()),
                "agent-b".into(),
                Some(Duration::from_millis(10)),
                |_| {},
            )
            .await
            .err()
            .expect("waiting on a background owner times out");
        assert!(err.contains("background command bash-42"), "{err}");
        assert!(err.contains("resource `db`"), "{err}");
        assert!(err.contains("agent-a"), "{err}");
        assert!(err.contains("wait_tasks"), "{err}");
        assert!(err.contains("kill_shell"), "{err}");

        drop(holder);
        assert_eq!(queued_len(&s), 0, "timed-out waiter was cancelled");
        let guard = s.acquire(Access::Resource("db".into())).await;
        drop(guard);
        assert_eq!(queued_len(&s), 0);
    }

    #[tokio::test]
    async fn foreground_holder_ignores_patience() {
        let s = sched();
        let holder = s
            .wait(
                Access::Resource("db".into()),
                "agent-a".into(),
                None,
                |_| {},
            )
            .await
            .unwrap();
        let mut waiter = Box::pin(s.wait(
            Access::Resource("db".into()),
            "agent-b".into(),
            Some(Duration::from_millis(1)),
            |_| {},
        ));
        for _ in 0..10 {
            tokio::select! {
                biased;
                res = &mut waiter => panic!(
                    "waiter must neither enter nor time out while a foreground holder runs: {}",
                    res.is_ok()
                ),
                _ = tokio::task::yield_now() => {}
            }
        }
        drop(holder);
        let guard = waiter
            .await
            .expect("waiter enters after foreground release");
        drop(guard);
        assert_eq!(queued_len(&s), 0);
    }

    #[tokio::test]
    async fn cancelling_a_waiting_future_removes_its_queue_entry() {
        let s = sched();
        let holder = s
            .wait(
                Access::Resource("db".into()),
                "agent-a".into(),
                None,
                |_| {},
            )
            .await
            .unwrap();
        {
            let mut waiter = Box::pin(s.wait(
                Access::Resource("db".into()),
                "agent-b".into(),
                Some(Duration::from_secs(60)),
                |_| {},
            ));
            tokio::select! {
                biased;
                res = &mut waiter => panic!("unexpected completion: {}", res.is_ok()),
                _ = tokio::task::yield_now() => {}
            }
        }
        assert_eq!(queued_len(&s), 1, "only the holder remains queued");
        drop(holder);
        assert_eq!(queued_len(&s), 0);
        let guard = s.acquire(Access::Resource("db".into())).await;
        drop(guard);
    }

    #[tokio::test]
    async fn observe_reports_blocker_changes_once_each() {
        let s = Arc::new(sched());
        let observed = Arc::new(Mutex::new(Vec::new()));
        let mut holder = s
            .wait(
                Access::Resource("db".into()),
                "agent-a".into(),
                None,
                |_| {},
            )
            .await
            .unwrap();

        let seen = observed.clone();
        let waiter_scheduler = s.clone();
        let task = tokio::spawn(async move {
            waiter_scheduler
                .wait(
                    Access::Resource("db".into()),
                    "agent-b".into(),
                    None,
                    |blocker| seen.lock().unwrap().push(blocker.clone()),
                )
                .await
        });

        yield_until(|| observed.lock().unwrap().len() == 1).await;
        assert_eq!(
            observed.lock().unwrap()[0],
            Blocker {
                resource: "resource `db`".into(),
                owner: "agent-a".into(),
                session: None,
                task: None,
                agent: None,
                agent_type: None,
                runtime_task: None,
                background: None,
                queued: false,
            }
        );

        holder.held_in_background("bash-1".into());
        yield_until(|| observed.lock().unwrap().len() == 2).await;
        assert_eq!(
            observed.lock().unwrap()[1].background.as_deref(),
            Some("bash-1")
        );

        // An unrelated queue change wakes the waiter without reporting the
        // unchanged blocker again.
        let extra = s.submit(Access::Resource("db".into()), "agent-c".into());
        drop(extra);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(observed.lock().unwrap().len(), 2);

        drop(holder);
        let guard = task
            .await
            .unwrap()
            .expect("waiter acquires after the background holder releases");
        drop(guard);
        assert_eq!(queued_len(&s), 0);
    }
}
