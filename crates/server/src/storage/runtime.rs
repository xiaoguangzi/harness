//! One bounded writer per backend. No task or session mutex is acquired on
//! the writer thread. A crashed writer must never be mistaken for a commit.
//!
//! Ordinary transitions share one short micro-batch instead of committing
//! once per event. A batch commits as soon as it reaches its event or byte
//! limit, when the window from its first write expires, or at once when a
//! recovery-critical write arrives. Flush barriers, process records, stop
//! requests and recovery actions never wait. The event log keeps every
//! transition in seq order; only the materialized rows (`runtime_tasks`,
//! `runtime_metrics`) collapse to the final state of the batch.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{DirBuilder, OpenOptions, TryLockError};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, RecvTimeoutError, SyncSender},
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use harness_core::runtime::{
    MAX_EVENTS, MAX_FINISHED, Metrics, RecoveryManager, TaskEvent, TaskState, TaskView, VERSION,
    store::{StoredSession, TaskStore, Transition},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::sync::oneshot;

/// How long an ordinary transition may wait for company in its batch. The
/// window starts at the first write of the batch, so no event waits longer.
const BATCH_WINDOW: Duration = Duration::from_millis(5);
/// Writes per batch, counting barriers and metrics.
const BATCH_WRITES: usize = 128;
/// Rendered payload budget per batch, so a burst stays small in memory.
const BATCH_BYTES: usize = 256 * 1024;
/// Approximate row overhead per queued write, added to its rendered size.
const ROW_OVERHEAD: usize = 256;

enum Write {
    Event(Transition),
    Metrics(String, Box<Metrics>),
    Flush(oneshot::Sender<Result<()>>),
}

/// A queued write with its encoded payload. Serializing once here lets the
/// batch enforce a byte budget and still insert the exact same body.
enum Entry {
    Flush(oneshot::Sender<Result<()>>),
    Event { record: Transition, body: String },
    Metrics { session: String, body: String },
}

impl Entry {
    fn is_flush(&self) -> bool {
        matches!(self, Self::Flush(_))
    }
}

/// A queued transition whose delay would change what a crash recovers:
/// a process record to adopt, a stop the user already asked for, or a
/// recovery action. Everything else may wait at most `BATCH_WINDOW`.
fn critical(record: &Transition) -> bool {
    record.process.is_some()
        || record.event.event_type == "task.recovered"
        || matches!(
            record.event.task.as_ref().map(|t| t.state),
            Some(TaskState::Cancelling)
        )
}

#[derive(Default)]
struct Batch {
    entries: Vec<Entry>,
    bytes: usize,
    started: Option<Instant>,
    /// Set by a barrier, a recovery-critical record, a full batch or an
    /// encode failure: the batch commits without waiting for its window.
    ready: bool,
    failure: Option<String>,
}

impl Batch {
    fn new(first: Write) -> Self {
        let mut batch = Self {
            started: Some(Instant::now()),
            ..Self::default()
        };
        batch.push(first);
        batch
    }

    fn push(&mut self, write: Write) {
        match write {
            Write::Flush(reply) => {
                self.entries.push(Entry::Flush(reply));
                self.ready = true;
            }
            Write::Event(record) => {
                self.ready |= critical(&record);
                match serde_json::to_string(&record.event) {
                    Ok(body) => {
                        self.bytes += body.len() + ROW_OVERHEAD;
                        self.entries.push(Entry::Event { record, body });
                    }
                    Err(error) => self.fail(format!("cannot encode runtime event: {error}")),
                }
            }
            Write::Metrics(session, metrics) => match serde_json::to_string(&metrics) {
                Ok(body) => {
                    self.bytes += body.len() + ROW_OVERHEAD;
                    self.entries.push(Entry::Metrics { session, body });
                }
                Err(error) => self.fail(format!("cannot encode runtime metrics: {error}")),
            },
        }
        self.ready |= self.full();
    }

    fn full(&self) -> bool {
        self.entries.len() >= BATCH_WRITES || self.bytes >= BATCH_BYTES
    }

    fn fail(&mut self, error: String) {
        self.failure = Some(error);
        self.ready = true;
    }

    /// Collects what is already queued once the batch stopped waiting, so a
    /// barrier commits the writes that arrived behind it in the same
    /// transaction instead of leaving them for another one.
    fn drain(&mut self, queue: &mpsc::Receiver<Write>) {
        while self.failure.is_none() && !self.full() {
            let Ok(write) = queue.try_recv() else { break };
            self.push(write);
        }
    }
}

pub(super) struct JournalDb {
    db: Arc<Mutex<Connection>>,
    leases: PathBuf,
    cwd: String,
    writer: SyncSender<Write>,
}

impl JournalDb {
    pub fn open(
        path: &Path,
        db: Arc<Mutex<Connection>>,
        cwd: &str,
    ) -> Result<Arc<RecoveryManager>> {
        let leases = path.with_extension("runtime-locks");
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&leases)?;
        let writer = spawn_writer(path, cwd)?;
        Ok(Arc::new(RecoveryManager::new(Arc::new(Self {
            db,
            leases,
            cwd: cwd.to_owned(),
            writer,
        }))))
    }
}

/// Starts the single runtime writer thread and returns the queue of writes.
fn spawn_writer(path: &Path, cwd: &str) -> Result<SyncSender<Write>> {
    let (writer, queue) = mpsc::sync_channel(1024);
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
    let workspace = cwd.to_owned();
    std::thread::Builder::new()
        .name("runtime-store".into())
        .spawn(move || {
            let mut error = None::<String>;
            while let Ok(first) = queue.recv() {
                let mut batch = Batch::new(first);
                // Only ordinary writes wait, and never past the window
                // measured from the first write of the batch.
                while !batch.ready {
                    let deadline = batch.started.unwrap_or_else(Instant::now) + BATCH_WINDOW;
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    match queue.recv_timeout(remaining) {
                        Ok(write) => batch.push(write),
                        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
                    }
                }
                batch.drain(&queue);
                let mut failure = batch.failure.take();
                if failure.is_none()
                    && batch.entries.iter().any(|entry| !entry.is_flush())
                    && let Err(e) = commit(&mut connection, &workspace, &batch.entries)
                {
                    error = Some(format!("{e:#}"));
                    failure = error.clone();
                }
                if let Some(failure) = &failure {
                    eprintln!(
                        "runtime journal write failed ({} queued writes): {failure}",
                        batch.entries.len()
                    );
                }
                for entry in batch.entries {
                    if let Entry::Flush(reply) = entry {
                        let _ = reply.send(match &(failure.as_ref().or(error.as_ref())) {
                            None => Ok(()),
                            Some(error) => {
                                Err(anyhow::anyhow!("runtime journal write failed: {error}"))
                            }
                        });
                    }
                }
            }
        })?;
    Ok(writer)
}

#[async_trait::async_trait]
impl TaskStore for JournalDb {
    fn unfinished(&self) -> Result<Vec<String>> {
        let db = self.db.lock().unwrap();
        let mut query = db.prepare(
            "SELECT DISTINCT session_id FROM runtime_tasks t
            JOIN sessions s ON s.id=t.session_id WHERE cwd=? AND terminal=0",
        )?;
        Ok(query
            .query_map([&self.cwd], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn load(&self, session: &str) -> Result<Option<StoredSession>> {
        ensure!(
            !session.is_empty()
                && session.len() <= 200
                && session
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')),
            "invalid runtime session id"
        );
        let lease = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.leases.join(format!("{session}.lock")))?;
        match lease.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let foreign: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=? AND cwd<>?)",
            params![session, self.cwd],
            |r| r.get(0),
        )?;
        ensure!(!foreign, "session belongs to another workspace");
        let (seq, last_shell, last_mcp, metrics) = tx
            .query_row(
                "SELECT seq,last_shell,last_mcp,body FROM runtime_metrics WHERE session_id=?",
                [session],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
            .unwrap_or((0, 0, 0, "{}".into()));
        let (seq, last_shell, last_mcp) = (
            u64::try_from(seq)?,
            u64::try_from(last_shell)?,
            u64::try_from(last_mcp)?,
        );
        let mut processes = std::collections::HashMap::new();
        let mut query = tx.prepare(
            "SELECT task_id,p.body FROM runtime_processes p
            JOIN runtime_tasks t ON t.id=p.task_id WHERE session_id=? AND terminal=0",
        )?;
        let mut rows = query.query([session])?;
        while let Some(row) = rows.next()? {
            processes.insert(
                row.get(0)?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            );
        }
        let mut tasks = Vec::new();
        let mut events = Vec::new();
        let mut query = tx.prepare(
            "SELECT body,schema_version FROM runtime_tasks WHERE session_id=? ORDER BY seq",
        )?;
        let mut rows = query.query([session])?;
        while let Some(row) = rows.next()? {
            ensure!(
                row.get::<_, u8>(1)? == VERSION,
                "unsupported runtime task version"
            );
            tasks.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
        }
        let mut query =
            tx.prepare("SELECT body FROM runtime_task_events WHERE session_id=? ORDER BY seq")?;
        for body in query.query_map([session], |row| row.get::<_, String>(0))? {
            events.push(Arc::new(serde_json::from_str::<TaskEvent>(&body?)?));
        }
        Ok(Some(StoredSession {
            lease,
            seq,
            tasks,
            processes,
            events,
            metrics: serde_json::from_str(&metrics)?,
            last_shell,
            last_mcp,
        }))
    }

    fn worktrees(&self) -> Result<Vec<serde_json::Value>> {
        let db = self.db.lock().unwrap();
        let mut query = db.prepare("SELECT body FROM runtime_worktrees ORDER BY created_at, id")?;
        Ok(query
            .query_map([], |row| row.get::<_, String>(0))?
            .map(|body| Ok(serde_json::from_str(&body?)?))
            .collect::<Result<_>>()?)
    }

    fn save_worktree(&self, lease: &serde_json::Value) -> Result<()> {
        let id = lease["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("worktree lease without an id")?;
        let text = |key: &str| lease[key].as_str().unwrap_or_default().to_owned();
        let session = text("session_id");
        let repo = text("repo");
        let dir = text("dir");
        let branch = text("branch");
        let base = text("base");
        let reason = text("reason");
        let status = lease["status"].as_str().unwrap_or("active").to_owned();
        ensure!(
            !session.is_empty()
                && !repo.is_empty()
                && !dir.is_empty()
                && !branch.is_empty()
                && !base.is_empty(),
            "incomplete worktree lease"
        );
        let now = harness_core::session::now();
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO runtime_worktrees
                (id,session_id,task_id,repo_root,dir,branch,base_commit,reason,status,owner_pid,created_at,updated_at,body)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
             ON CONFLICT(id) DO UPDATE SET
                session_id=excluded.session_id, task_id=excluded.task_id,
                repo_root=excluded.repo_root, dir=excluded.dir,
                branch=excluded.branch, base_commit=excluded.base_commit,
                reason=excluded.reason, status=excluded.status,
                owner_pid=excluded.owner_pid, updated_at=excluded.updated_at,
                body=excluded.body",
            params![
                id,
                session,
                lease["task_id"].as_str(),
                repo,
                dir,
                branch,
                base,
                reason,
                status,
                lease["owner_pid"].as_i64().unwrap_or_default(),
                lease["created_at"].as_i64().unwrap_or(now as i64),
                now as i64,
                serde_json::to_string(lease)?,
            ],
        )?;
        Ok(())
    }

    fn remove_worktree(&self, id: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM runtime_worktrees WHERE id=?", [id])?;
        Ok(())
    }

    fn record_result(
        &self,
        session: &str,
        child: Option<usize>,
        position: usize,
        result: &serde_json::Value,
    ) -> Result<()> {
        let scope = child.map(i64::try_from).transpose()?.unwrap_or(-1);
        let id = result["tool_use_id"]
            .as_str()
            .context("tool result without an id")?;
        let db = self.db.lock().unwrap();
        db.prepare_cached(
            "INSERT OR REPLACE INTO pending_tool_results(session_id,scope,position,call_id,body)
            SELECT id,?,?,?,? FROM sessions WHERE id=? AND cwd=?",
        )?
        .execute(params![
            scope,
            i64::try_from(position)?,
            id,
            result.to_string(),
            session,
            self.cwd
        ])?;
        Ok(())
    }

    fn append(&self, record: Transition) {
        let _ = self.writer.send(Write::Event(record));
    }
    fn metrics(&self, session: &str, metrics: Metrics) {
        let _ = self
            .writer
            .send(Write::Metrics(session.into(), Box::new(metrics)));
    }

    async fn flush(&self) -> Result<()> {
        let (reply, response) = oneshot::channel();
        self.writer
            .send(Write::Flush(reply))
            .map_err(|_| anyhow::anyhow!("runtime writer stopped"))?;
        response
            .await
            .context("lost runtime commit acknowledgement")?
    }
}

// The paired snapshot is safe for older readers too. A completed result
// may replace only its own slot in the latest snapshot, even if a provider
// reuses call ids in later rounds or another agent uses the same id.
pub(super) fn apply_results(
    db: &Connection,
    id: &str,
    scope: i64,
    messages: &mut [harness_core::llm::Message],
) -> Result<()> {
    let Some((position, last)) = messages.iter_mut().enumerate().next_back() else {
        return Ok(());
    };
    if last.role != "user" {
        return Ok(());
    }
    let mut query = db.prepare_cached("SELECT call_id,body FROM pending_tool_results WHERE session_id=? AND scope=? AND position=?")?;
    let mut rows = query.query(params![id, scope, i64::try_from(position)?])?;
    while let Some(row) = rows.next()? {
        let call_id: String = row.get(0)?;
        if let Some(slot) = last
            .content
            .iter_mut()
            .find(|b| b["type"] == "tool_result" && b["tool_use_id"] == call_id)
        {
            let result: serde_json::Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
            ensure!(
                result["type"] == "tool_result" && result["tool_use_id"] == call_id,
                "invalid saved tool result"
            );
            *slot = result;
        }
    }
    Ok(())
}

fn commit(db: &mut Connection, cwd: &str, entries: &[Entry]) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The session row decides whether a queued write still belongs to a
    // conversation. A deleted or rewound conversation must not be
    // resurrected by an in-flight callback: the session store creates the
    // row first. Check each session once per batch.
    let mut present = BTreeSet::new();
    let mut missing = BTreeSet::new();
    let mut bodies = BTreeMap::<&str, Body<'_>>::new();
    let mut events = Vec::<(&TaskEvent, &str)>::new();
    let mut views = BTreeMap::<&str, (&str, i64, &TaskView)>::new();
    let mut processes = Vec::<&Transition>::new();
    for entry in entries {
        let (session, body) = match entry {
            Entry::Flush(_) => continue,
            Entry::Event { record, .. } => (
                record.event.session_id.as_str(),
                record.metrics.as_deref().map(Body::Metrics),
            ),
            Entry::Metrics { session, body } => (session.as_str(), Some(Body::Text(body))),
        };
        if missing.contains(session) {
            continue;
        }
        if !present.contains(session) {
            let exists: bool = tx
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=? AND cwd=?)")?
                .query_row(params![session, cwd], |r| r.get(0))?;
            if !exists {
                missing.insert(session);
                continue;
            }
            tx.prepare_cached("INSERT OR IGNORE INTO runtime_metrics(session_id) VALUES (?)")?
                .execute([session])?;
            present.insert(session);
        }
        if let Some(body) = body {
            // Metrics are cumulative snapshots: only the newest one in the
            // batch can be read back after the commit.
            bodies.insert(session, body);
        }
        if let Entry::Event { record, body } = entry {
            if let Some(view) = &record.event.task {
                // Only the final view of a task is materialized. Intermediate
                // states stay in the event log below, in seq order.
                views.insert(view.id(), (session, i64::try_from(record.event.seq)?, view));
                processes.push(record);
            }
            events.push((&record.event, body.as_str()));
        }
    }

    // The event log keeps every transition and its original seq. The replay
    // cursor, sequence checks and trims still see every one of them.
    let mut sequences = BTreeMap::<&str, Sequence>::new();
    for session in &present {
        let (seq, shell, mcp) = tx
            .prepare_cached(
                "SELECT seq,last_shell,last_mcp FROM runtime_metrics WHERE session_id=?",
            )?
            .query_row([session], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
        sequences.insert(
            *session,
            Sequence {
                seq,
                shell,
                mcp,
                advanced: false,
            },
        );
    }
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO runtime_task_events(session_id,seq,task_id,at,type,body) VALUES(?,?,?,?,?,?)",
        )?;
        for (event, body) in &events {
            let state = sequences
                .get_mut(event.session_id.as_str())
                .context("runtime event for an unresolved session")?;
            let seq = i64::try_from(event.seq)?;
            ensure!(seq > state.seq, "runtime event sequence conflict");
            state.seq = seq;
            state.advanced = true;
            let handle = event
                .task
                .as_ref()
                .and_then(|t| t.handle.as_deref())
                .unwrap_or_default();
            let number = |prefix| {
                handle
                    .strip_prefix(prefix)
                    .and_then(|n| n.parse::<i64>().ok())
                    .unwrap_or_default()
            };
            state.shell = state.shell.max(number("shell_"));
            state.mcp = state.mcp.max(number("mcp_"));
            insert.execute(params![
                &event.session_id,
                seq,
                event.task.as_ref().map(|t| t.id()),
                i64::try_from(event.at)?,
                event.event_type,
                body,
            ])?;
        }
    }
    {
        let mut upsert = tx.prepare_cached(
            "INSERT INTO runtime_tasks(id,session_id,seq,call_id,parent_id,kind,tool,state,terminal,updated_at,schema_version,body)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET seq=excluded.seq,kind=excluded.kind,
            state=excluded.state,terminal=excluded.terminal,updated_at=excluded.updated_at,body=excluded.body
            WHERE session_id=excluded.session_id",
        )?;
        for (session, seq, view) in views.values() {
            let task = &view.descriptor;
            upsert.execute(params![
                task.id,
                session,
                seq,
                task.call_id,
                task.parent,
                serde_json::to_value(task.kind)?.as_str(),
                task.tool,
                serde_json::to_value(view.state)?.as_str(),
                view.state.terminal(),
                i64::try_from(view.updated_at)?,
                VERSION,
                serde_json::to_string(view)?,
            ])?;
        }
    }
    // A process record is part of the recovery state of its task, so it
    // follows the row it references in the same transaction.
    for record in &processes {
        let view = record
            .event
            .task
            .as_ref()
            .context("process without a task")?;
        if let Some(process) = &record.process {
            tx.prepare_cached("INSERT INTO runtime_processes(task_id,body) VALUES(?,?)")?
                .execute(params![view.id(), serde_json::to_string(process)?])?;
        } else if view.state.terminal() && view.result_ref.is_some() {
            tx.prepare_cached("DELETE FROM runtime_processes WHERE task_id=?")?
                .execute([view.id()])?;
        }
    }
    // One write per session and batch: the final sequence, the high-water
    // process handles and the newest metrics snapshot.
    for (session, state) in &sequences {
        if let Some(body) = bodies.get(session) {
            let text = match body {
                Body::Text(text) => Cow::Borrowed(*text),
                Body::Metrics(metrics) => Cow::Owned(serde_json::to_string(metrics)?),
            };
            tx.prepare_cached(
                "UPDATE runtime_metrics SET seq=?,last_shell=?,last_mcp=?,body=? WHERE session_id=?",
            )?
            .execute(params![state.seq, state.shell, state.mcp, text.as_ref(), session])?;
        } else {
            tx.prepare_cached(
                "UPDATE runtime_metrics SET seq=?,last_shell=?,last_mcp=? WHERE session_id=?",
            )?
            .execute(params![state.seq, state.shell, state.mcp, session])?;
        }
        let seq = u64::try_from(state.seq)?;
        if !state.advanced || seq == 0 {
            continue;
        }
        if seq > MAX_EVENTS as u64 {
            tx.prepare_cached("DELETE FROM runtime_task_events WHERE session_id=? AND seq<=?")?
                .execute(params![session, i64::try_from(seq - MAX_EVENTS as u64)?])?;
        }
        if seq > MAX_FINISHED as u64 {
            tx.prepare_cached("DELETE FROM runtime_tasks WHERE session_id=? AND terminal=1 AND seq<=(
                SELECT seq FROM runtime_tasks WHERE session_id=? AND terminal=1 ORDER BY seq DESC LIMIT 1 OFFSET ?)")?
                .execute(params![session, session, i64::try_from(MAX_FINISHED)?])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// What a batch may change about one session's metrics row.
enum Body<'a> {
    Text(&'a str),
    Metrics(&'a Metrics),
}

/// The committed sequence of a session plus the counter advances of a batch.
struct Sequence {
    seq: i64,
    shell: i64,
    mcp: i64,
    /// Only a batch that appended an event trims the log.
    advanced: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::runtime::supervisor::ProcessRecord;

    #[test]
    fn worktree_leases_round_trip_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.db");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(include_str!("runtime.sql"))
            .unwrap();
        let (writer, _queue) = mpsc::sync_channel(1);
        let store = JournalDb {
            db: Arc::new(Mutex::new(connection)),
            leases: dir.path().join("locks"),
            cwd: "/w".into(),
            writer,
        };
        let lease = serde_json::json!({
            "id": "k1",
            "session_id": "s1",
            "task_id": "7",
            "owned_by": "web task 7",
            "owner_pid": 123,
            "status": "active",
            "repo": "/repo",
            "dir": "/trees/repo-auto-1",
            "workdir": "/trees/repo-auto-1",
            "branch": "harness/auto-1",
            "base": "a".repeat(40),
            "reason": "automatic",
            "automatic": true,
            "report": {"kept": true, "conflicts": ["f.txt"]},
            "created_at": 100,
            "updated_at": 100,
        });
        assert!(store.worktrees().unwrap().is_empty());
        store.save_worktree(&lease).unwrap();
        let saved = store.worktrees().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0]["session_id"], "s1");
        assert_eq!(saved[0]["report"]["conflicts"][0], "f.txt");
        // Updating by the same id replaces the body rather than duplicating.
        let mut updated = lease.clone();
        updated["status"] = serde_json::json!("kept");
        store.save_worktree(&updated).unwrap();
        let saved = store.worktrees().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0]["status"], "kept");
        store.remove_worktree("k1").unwrap();
        assert!(store.worktrees().unwrap().is_empty());
    }

    /// A database with the runtime journal schema and one saved session.
    fn journal_db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.db");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON;
                 CREATE TABLE sessions(id TEXT PRIMARY KEY, cwd TEXT NOT NULL);",
            )
            .unwrap();
        connection
            .execute_batch(include_str!("runtime.sql"))
            .unwrap();
        connection
            .execute("INSERT INTO sessions(id,cwd) VALUES('s1','/w')", [])
            .unwrap();
        (dir, path)
    }

    fn store(dir: &tempfile::TempDir, path: &Path) -> JournalDb {
        let connection = Connection::open(path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        JournalDb {
            db: Arc::new(Mutex::new(connection)),
            leases: dir.path().join("locks"),
            cwd: "/w".into(),
            writer: spawn_writer(path, "/w").unwrap(),
        }
    }

    fn view(id: &str, state: &str, seq: u64) -> TaskView {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "session_id": "s1",
            "agent_id": null,
            "call_id": null,
            "parent": null,
            "kind": "file",
            "tool": "read",
            "cancel": "finish",
            "created_at": 1,
            "state": state,
            "phase": "running",
            "wait": null,
            "background": false,
            "handle": null,
            "elapsed_ms": 0,
            "updated_at": seq,
            "seq": seq,
            "timing": {},
        }))
        .unwrap()
    }

    fn event(id: &str, seq: u64, kind: &str, state: &str) -> Arc<TaskEvent> {
        Arc::new(TaskEvent {
            v: VERSION,
            seq,
            at: 1_000 + seq,
            session_id: "s1".into(),
            event_type: kind.into(),
            task: Some(view(id, state, seq)),
            queue: None,
        })
    }

    fn transition(id: &str, seq: u64, kind: &str, state: &str) -> Transition {
        Transition {
            lease: None,
            event: event(id, seq, kind, state),
            metrics: None,
            process: None,
        }
    }

    fn process_record() -> ProcessRecord {
        serde_json::from_value(serde_json::json!({
            "pid": 42,
            "nonce": "n",
            "fingerprint": "f",
            "lease": [],
            "deadline_ms": null,
            "service": false,
        }))
        .unwrap()
    }

    fn rows(connection: &Connection, sql: &str) -> Vec<String> {
        let mut query = connection.prepare(sql).unwrap();
        let mut result = query.query([]).unwrap();
        let mut out = Vec::new();
        while let Some(row) = result.next().unwrap() {
            out.push(match row.get_ref(0).unwrap() {
                rusqlite::types::ValueRef::Null => "null".into(),
                rusqlite::types::ValueRef::Integer(value) => value.to_string(),
                rusqlite::types::ValueRef::Real(value) => value.to_string(),
                rusqlite::types::ValueRef::Text(value) => String::from_utf8_lossy(value).into(),
                rusqlite::types::ValueRef::Blob(_) => "blob".into(),
            });
        }
        out
    }

    #[test]
    fn a_batch_keeps_every_event_and_only_the_final_task_and_metrics_state() {
        let (_dir, path) = journal_db();
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        // queued -> running -> waiting -> completed inside one window.
        let states = [
            ("task.queued", "queued"),
            ("task.phase", "running"),
            ("task.waiting", "waiting"),
            ("task.completed", "completed"),
        ];
        let mut batch = Batch::new(Write::Event(transition("t1", 1, states[0].0, states[0].1)));
        for (index, (kind, state)) in states.iter().enumerate().skip(1) {
            batch.push(Write::Event(transition(
                "t1",
                index as u64 + 1,
                kind,
                state,
            )));
        }
        let mut metrics = Metrics::default();
        metrics.completed_by_kind.insert("file".into(), 1);
        batch.push(Write::Metrics("s1".into(), Box::new(metrics)));
        commit(&mut connection, "/w", &batch.entries).unwrap();

        // Every transition stays replayable in its original order.
        let events = rows(
            &connection,
            "SELECT body FROM runtime_task_events WHERE session_id='s1' ORDER BY seq",
        );
        assert_eq!(events.len(), 4);
        for (index, body) in events.iter().enumerate() {
            let event: TaskEvent = serde_json::from_str(body).unwrap();
            assert_eq!(event.seq, index as u64 + 1);
            assert_eq!(event.event_type, states[index].0);
        }
        // The materialized rows only hold the end state of the batch.
        assert_eq!(
            rows(&connection, "SELECT state FROM runtime_tasks WHERE id='t1'"),
            ["completed"]
        );
        assert_eq!(
            rows(&connection, "SELECT seq FROM runtime_tasks WHERE id='t1'"),
            ["4"]
        );
        assert_eq!(
            rows(
                &connection,
                "SELECT seq FROM runtime_metrics WHERE session_id='s1'"
            ),
            ["4"]
        );
        assert!(
            rows(
                &connection,
                "SELECT body FROM runtime_metrics WHERE session_id='s1'"
            )[0]
            .contains("completed_by_kind")
        );
        // A metrics-only batch rewrites the body without advancing the cursor.
        let later = Batch::new(Write::Metrics("s1".into(), Box::new(Metrics::default())));
        commit(&mut connection, "/w", &later.entries).unwrap();
        assert_eq!(
            rows(
                &connection,
                "SELECT seq FROM runtime_metrics WHERE session_id='s1'"
            ),
            ["4"]
        );
        assert!(
            rows(
                &connection,
                "SELECT body FROM runtime_metrics WHERE session_id='s1'"
            )[0]
            .ends_with("\"completed_by_kind\":{}}")
        );
    }

    #[test]
    fn a_duplicate_sequence_rolls_the_whole_batch_back() {
        let (_dir, path) = journal_db();
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let first = Batch::new(Write::Event(transition("t1", 2, "task.phase", "running")));
        commit(&mut connection, "/w", &first.entries).unwrap();
        // seq 2 again, then a valid seq 3: nothing of the batch may land.
        let mut batch = Batch::new(Write::Event(transition("t1", 2, "task.phase", "running")));
        batch.push(Write::Event(transition("t2", 3, "task.queued", "queued")));
        assert!(commit(&mut connection, "/w", &batch.entries).is_err());
        assert_eq!(
            rows(
                &connection,
                "SELECT seq FROM runtime_task_events WHERE session_id='s1' ORDER BY seq"
            ),
            ["2"]
        );
        assert_eq!(
            rows(&connection, "SELECT id FROM runtime_tasks ORDER BY id"),
            ["t1"]
        );
        assert_eq!(
            rows(
                &connection,
                "SELECT seq FROM runtime_metrics WHERE session_id='s1'"
            ),
            ["2"]
        );
    }

    #[test]
    fn a_process_record_commits_with_its_task_and_is_dropped_by_the_terminal_state() {
        let (_dir, path) = journal_db();
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let mut attach = transition("t1", 1, "task.updated", "running");
        attach.process = Some(Box::new(process_record()));
        // The attach and the finished state may share one batch: the process
        // row is inserted and then removed by the terminal transition.
        let mut finished = transition("t1", 2, "task.completed", "completed");
        let mut terminal = (*finished.event).clone();
        let mut terminal_view = terminal.task.take().unwrap();
        terminal_view.result_ref = Some("process:t1".into());
        terminal.task = Some(terminal_view);
        finished.event = Arc::new(terminal);
        let mut batch = Batch::new(Write::Event(attach));
        batch.push(Write::Event(finished));
        commit(&mut connection, "/w", &batch.entries).unwrap();
        assert!(rows(&connection, "SELECT task_id FROM runtime_processes").is_empty());
        assert_eq!(
            rows(&connection, "SELECT state FROM runtime_tasks WHERE id='t1'"),
            ["completed"]
        );
        // An attach alone survives, so a crash can still adopt the process.
        let mut running = transition("t2", 3, "task.updated", "running");
        running.process = Some(Box::new(process_record()));
        let batch = Batch::new(Write::Event(running));
        commit(&mut connection, "/w", &batch.entries).unwrap();
        assert_eq!(
            rows(&connection, "SELECT task_id FROM runtime_processes"),
            ["t2"]
        );
    }

    #[test]
    fn a_full_batch_stops_waiting() {
        let mut batch = Batch::new(Write::Event(transition("t1", 1, "task.phase", "running")));
        assert!(!batch.ready);
        for seq in 2..=BATCH_WRITES as u64 {
            batch.push(Write::Event(transition("t1", seq, "task.phase", "running")));
        }
        assert!(batch.ready);
        assert_eq!(batch.entries.len(), BATCH_WRITES);
        // One oversized payload commits on its own.
        let mut big = transition("t1", 1, "task.phase", "running");
        let mut huge = (*big.event).clone();
        huge.event_type = "x".repeat(BATCH_BYTES);
        big.event = Arc::new(huge);
        let batch = Batch::new(Write::Event(big));
        assert!(batch.ready);
        // A barrier ends the batch at once as well.
        assert!(Batch::new(Write::Flush(tokio::sync::oneshot::channel().0)).ready);
    }

    #[test]
    fn a_missing_session_is_never_resurrected() {
        let (_dir, path) = journal_db();
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let mut batch = Batch::new(Write::Metrics("gone".into(), Box::new(Metrics::default())));
        batch.push(Write::Event(Transition {
            lease: None,
            event: Arc::new(TaskEvent {
                v: VERSION,
                seq: 1,
                at: 1,
                session_id: "gone".into(),
                event_type: "task.phase".into(),
                task: None,
                queue: None,
            }),
            metrics: None,
            process: None,
        }));
        commit(&mut connection, "/w", &batch.entries).unwrap();
        assert!(rows(&connection, "SELECT seq FROM runtime_task_events").is_empty());
        assert!(rows(&connection, "SELECT session_id FROM runtime_metrics").is_empty());
    }

    #[test]
    fn recovery_critical_writes_never_wait_for_the_window() {
        let mut attach = transition("t1", 1, "task.updated", "running");
        attach.process = Some(Box::new(process_record()));
        assert!(critical(&attach));
        assert!(critical(&transition("t1", 2, "task.updated", "cancelling")));
        assert!(critical(&transition(
            "t1",
            3,
            "task.recovered",
            "completed"
        )));
        // Ordinary stage changes, queue updates and terminal transitions may
        // share a window; the tool result itself is recorded separately.
        assert!(!critical(&transition("t1", 4, "task.queued", "queued")));
        assert!(!critical(&transition("t1", 5, "task.phase", "running")));
        assert!(!critical(&transition("t1", 6, "task.phase", "waiting")));
        assert!(!critical(&transition(
            "t1",
            7,
            "task.handed_off",
            "background"
        )));
        assert!(!critical(&transition(
            "t1",
            8,
            "task.completed",
            "completed"
        )));
    }

    #[tokio::test]
    async fn a_flush_barrier_commits_pending_events_in_one_transaction() {
        let (dir, path) = journal_db();
        let store = store(&dir, &path);
        for (index, (kind, state)) in [
            ("task.queued", "queued"),
            ("task.phase", "running"),
            ("task.phase", "waiting"),
            ("task.completed", "completed"),
        ]
        .iter()
        .enumerate()
        {
            store.append(transition("t1", index as u64 + 1, kind, state));
        }
        store.flush().await.unwrap();
        let reader = Connection::open(&path).unwrap();
        assert_eq!(
            rows(
                &reader,
                "SELECT seq FROM runtime_task_events WHERE session_id='s1' ORDER BY seq"
            ),
            ["1", "2", "3", "4"]
        );
        assert_eq!(
            rows(&reader, "SELECT state FROM runtime_tasks WHERE id='t1'"),
            ["completed"]
        );
    }

    #[tokio::test]
    async fn ordinary_events_commit_within_the_window_without_a_barrier() {
        let (dir, path) = journal_db();
        let store = store(&dir, &path);
        let queued = Instant::now();
        store.append(transition("t1", 1, "task.queued", "queued"));
        // No flush: the writer commits the batch when its window ends.
        loop {
            let reader = Connection::open(&path).unwrap();
            let saved = rows(
                &reader,
                "SELECT seq FROM runtime_task_events WHERE session_id='s1'",
            );
            if saved == ["1"] {
                break;
            }
            assert!(
                queued.elapsed() < Duration::from_secs(2),
                "an ordinary event did not commit within its window"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // A recovery-critical transition skips the remaining window.
        let started = Instant::now();
        store.append(transition("t1", 2, "task.updated", "cancelling"));
        store.flush().await.unwrap();
        assert!(started.elapsed() < BATCH_WINDOW);
    }
}
