//! One bounded writer per backend. No task or session mutex is acquired on
//! the writer thread. A crashed writer must never be mistaken for a commit.
//!
//! Ordinary transitions and subagent saves share one short micro-batch
//! instead of committing once per write. A batch commits as soon as it
//! reaches its event or byte limit, when the window from its first write
//! expires, or at once when a recovery-critical write arrives. A flush
//! barrier with writes ahead of it waits at most `FLUSH_WINDOW` so the
//! barriers of one parallel tool wave share a transaction; a barrier with
//! nothing queued still returns at once, and process records, stop requests
//! and recovery actions never wait. The event log keeps every transition in
//! seq order; only the materialized rows (`runtime_tasks`, `runtime_metrics`)
//! collapse to the final state of the batch.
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
/// How long a flush barrier that has writes ahead of it may wait for other
/// barriers that are already being issued, so concurrent tool admissions
/// share one commit. A barrier with nothing queued ahead of it still returns
/// at once, and recovery-critical writes still commit without waiting.
const FLUSH_WINDOW: Duration = Duration::from_millis(5);
/// Approximate row overhead per queued write, added to its rendered size.
const ROW_OVERHEAD: usize = 256;

pub(super) enum Write {
    Event(Transition),
    Metrics(String, Box<Metrics>),
    Subagent(super::SubagentWrite),
    Flush(oneshot::Sender<Result<()>>),
}

/// A queued write with its encoded payload. Serializing once here lets the
/// batch enforce a byte budget and still insert the exact same body.
enum Entry {
    Flush(oneshot::Sender<Result<()>>),
    Event {
        record: Transition,
        body: String,
        metrics: Option<String>,
    },
    Metrics {
        session: String,
        body: String,
    },
    Subagent {
        job: super::SubagentJob,
        reply: SyncSender<Result<bool>>,
    },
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
    /// When a flush barrier with writes ahead of it arrived. The batch closes
    /// after at most `FLUSH_WINDOW` from here.
    flush_started: Option<Instant>,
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
                if self.entries.iter().any(|entry| !entry.is_flush()) {
                    // Concurrent barriers (a parallel tool wave admitting at
                    // once) can share the commit already being filled.
                    self.flush_started.get_or_insert_with(Instant::now);
                } else {
                    // Nothing is queued ahead of this barrier: answer it now.
                    self.ready = true;
                }
            }
            Write::Event(record) => {
                self.ready |= critical(&record);
                let encoded = serde_json::to_string(&record.event)
                    .map_err(|error| format!("cannot encode runtime event: {error}"))
                    .and_then(|body| {
                        let metrics = record
                            .metrics
                            .as_deref()
                            .map(serde_json::to_string)
                            .transpose()
                            .map_err(|error| format!("cannot encode runtime metrics: {error}"))?;
                        Ok((body, metrics))
                    });
                match encoded {
                    Ok((body, metrics)) => {
                        self.bytes += body.len() + ROW_OVERHEAD;
                        self.bytes += metrics.as_ref().map_or(0, String::len);
                        self.entries.push(Entry::Event {
                            record,
                            body,
                            metrics,
                        });
                    }
                    Err(error) => self.fail(error),
                }
            }
            Write::Metrics(session, metrics) => match serde_json::to_string(&metrics) {
                Ok(body) => {
                    self.bytes += body.len() + ROW_OVERHEAD;
                    self.entries.push(Entry::Metrics { session, body });
                }
                Err(error) => self.fail(format!("cannot encode runtime metrics: {error}")),
            },
            Write::Subagent(write) => {
                // The job's payload was already allocated by its caller; it
                // does not add rendered runtime data to this batch's budget.
                self.bytes += ROW_OVERHEAD;
                self.entries.push(Entry::Subagent {
                    job: write.job,
                    reply: write.reply,
                });
            }
        }
        self.ready |= self.full();
    }

    fn full(&self) -> bool {
        self.entries.len() >= BATCH_WRITES || self.bytes >= BATCH_BYTES
    }

    /// The next instant this batch must close: its window ends, or the brief
    /// flush coalescing window does.
    fn deadline(&self) -> Option<Instant> {
        let window = self.started.map(|started| started + BATCH_WINDOW);
        let flush = self.flush_started.map(|started| started + FLUSH_WINDOW);
        match (window, flush) {
            (Some(window), Some(flush)) => Some(window.min(flush)),
            (window, flush) => window.or(flush),
        }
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
    results: ResultQueue,
}

/// Tool results become durable before their call returns, so they never wait
/// for a timer. Results that are queued while another writes share its next
/// transaction.
#[derive(Default)]
struct ResultQueue {
    pending: Mutex<Vec<QueuedResult>>,
    commit: Mutex<()>,
}

struct QueuedResult {
    session: String,
    scope: i64,
    position: i64,
    call_id: String,
    body: String,
    reply: SyncSender<Result<()>>,
}

impl JournalDb {
    pub fn open(
        path: &Path,
        db: Arc<Mutex<Connection>>,
        cwd: &str,
    ) -> Result<(Arc<RecoveryManager>, SyncSender<Write>)> {
        let leases = path.with_extension("runtime-locks");
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&leases)?;
        let writer = spawn_writer(path, cwd)?;
        let queue = writer.clone();
        let runtime = Arc::new(RecoveryManager::new(Arc::new(Self {
            db,
            leases,
            cwd: cwd.to_owned(),
            writer,
            results: ResultQueue::default(),
        })));
        Ok((runtime, queue))
    }

    /// Writes the results that were ready together in one transaction. They
    /// were already durable before their call returned; this only groups
    /// their commits without delaying any of them.
    fn write_results(&self, batch: Vec<QueuedResult>) {
        let mut db = self.db.lock().unwrap();
        let outcome = (|| -> Result<()> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut insert = tx.prepare_cached(
                    "INSERT OR REPLACE INTO pending_tool_results(session_id,scope,position,call_id,body)
                     SELECT id,?,?,?,? FROM sessions WHERE id=? AND cwd=?",
                )?;
                for item in &batch {
                    insert.execute(params![
                        item.scope,
                        item.position,
                        item.call_id,
                        item.body,
                        item.session,
                        self.cwd
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })();
        let error = outcome.as_ref().err().map(|error| format!("{error:#}"));
        for item in batch {
            let result = match &error {
                None => Ok(()),
                Some(error) => Err(anyhow::anyhow!("could not record tool result: {error}")),
            };
            let _ = item.reply.send(result);
        }
    }
}

/// Starts the single runtime writer thread and returns the queue of writes.
fn spawn_writer(path: &Path, cwd: &str) -> Result<SyncSender<Write>> {
    let (writer, queue) = mpsc::sync_channel(1024);
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
    let workspace = cwd.to_owned();
    let database = path.to_path_buf();
    std::thread::Builder::new()
        .name("runtime-store".into())
        .spawn(move || {
            let mut error = None::<String>;
            let mut finished_counts = BTreeMap::<String, usize>::new();
            while let Ok(first) = queue.recv() {
                let mut batch = Batch::new(first);
                // Only ordinary writes wait, and never past the window
                // measured from the first write of the batch.
                while !batch.ready {
                    let deadline = batch.deadline().unwrap_or_else(Instant::now);
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    match queue.recv_timeout(remaining) {
                        Ok(write) => batch.push(write),
                        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
                    }
                }
                batch.drain(&queue);
                let mut outcomes = Vec::new();
                let mut failure = batch.failure.take();
                if failure.is_none() && batch.entries.iter().any(|entry| !entry.is_flush()) {
                    match commit(
                        &mut connection,
                        &database,
                        &workspace,
                        &batch.entries,
                        &mut finished_counts,
                    ) {
                        Ok(saved) => outcomes = saved,
                        Err(e) => {
                            error = Some(format!("{e:#}"));
                            failure = error.clone();
                        }
                    }
                }
                if let Some(failure) = &failure {
                    eprintln!(
                        "runtime journal write failed ({} queued writes): {failure}",
                        batch.entries.len()
                    );
                }
                let mut outcomes = outcomes.into_iter();
                for entry in batch.entries {
                    let saved = outcomes.next().flatten();
                    match entry {
                        Entry::Flush(sender) => {
                            let _ = sender.send(match failure.as_ref().or(error.as_ref()) {
                                None => Ok(()),
                                Some(error) => {
                                    Err(anyhow::anyhow!("runtime journal write failed: {error}"))
                                }
                            });
                        }
                        Entry::Subagent { reply, .. } => {
                            let result = match failure.as_ref().or(error.as_ref()) {
                                Some(error) => {
                                    Err(anyhow::anyhow!("runtime journal write failed: {error}"))
                                }
                                None => saved.unwrap_or_else(|| {
                                    Err(anyhow::anyhow!("subagent save did not produce a result"))
                                }),
                            };
                            let _ = reply.send(result);
                        }
                        _ => {}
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
        let (reply, response) = mpsc::sync_channel(1);
        self.results.pending.lock().unwrap().push(QueuedResult {
            session: session.to_owned(),
            scope,
            position: i64::try_from(position)?,
            call_id: id.to_owned(),
            body: result.to_string(),
            reply,
        });
        loop {
            if let Ok(result) = response.try_recv() {
                return result;
            }
            let leader = self.results.commit.lock().unwrap();
            if let Ok(result) = response.try_recv() {
                return result;
            }
            let batch = std::mem::take(&mut *self.results.pending.lock().unwrap());
            if !batch.is_empty() {
                self.write_results(batch);
            }
            drop(leader);
        }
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

/// One task view rendered for its upsert, built before the transaction.
struct RenderedView<'a> {
    session: &'a str,
    seq: i64,
    view: &'a TaskView,
    kind: String,
    state: String,
    body: String,
}

/// The non-database work of one queued event: its rendered task view and
/// process record body, ready to insert.
struct PreparedEvent<'a> {
    view: Option<RenderedView<'a>>,
    process: Option<String>,
}

fn commit(
    db: &mut Connection,
    path: &Path,
    cwd: &str,
    entries: &[Entry],
    finished_counts: &mut BTreeMap<String, usize>,
) -> Result<Vec<Option<Result<bool>>>> {
    // JSON rendering, kind/state names and process bodies depend only on the
    // queued writes, so they are all done before reserving the writer.
    let prepared = entries
        .iter()
        .map(|entry| match entry {
            Entry::Event { record, .. } => {
                let view = match &record.event.task {
                    Some(view) => Some(RenderedView {
                        session: record.event.session_id.as_str(),
                        seq: i64::try_from(record.event.seq)?,
                        view,
                        kind: serde_json::to_value(view.descriptor.kind)?
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        state: serde_json::to_value(view.state)?
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        body: serde_json::to_string(view)?,
                    }),
                    None => None,
                };
                let process = record
                    .process
                    .as_ref()
                    .map(|process| serde_json::to_string(process))
                    .transpose()?;
                Ok(Some(PreparedEvent { view, process }))
            }
            _ => Ok(None),
        })
        .collect::<Result<Vec<_>>>()?;
    let mut outcomes: Vec<Option<Result<bool>>> = (0..entries.len()).map(|_| None).collect();
    // A legacy database is copied once before the first new-format subagent
    // save. VACUUM INTO needs its own statement, so it runs before the shared
    // transaction; a save whose backup fails is answered on its own.
    for (index, entry) in entries.iter().enumerate() {
        if let Entry::Subagent { job, .. } = entry
            && let Err(error) = super::backup_before_migration(
                db,
                path,
                cwd,
                &job.id,
                job.position,
                job.update.is_some(),
            )
        {
            outcomes[index] = Some(Err(error));
        }
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The session row decides whether a queued write still belongs to a
    // conversation. A deleted or rewound conversation must not be
    // resurrected by an in-flight callback: the session store creates the
    // row first. Check each session once per batch.
    let mut present = BTreeSet::new();
    let mut missing = BTreeSet::new();
    let mut bodies = BTreeMap::<&str, &str>::new();
    let mut events = Vec::<(&TaskEvent, &str)>::new();
    let mut views = BTreeMap::<String, RenderedView<'_>>::new();
    let mut processes = Vec::<(&TaskView, Option<String>)>::new();
    for (entry, prepared) in entries.iter().zip(prepared) {
        let (session, body) = match entry {
            Entry::Flush(_) | Entry::Subagent { .. } => continue,
            Entry::Event {
                record, metrics, ..
            } => (record.event.session_id.as_str(), metrics.as_deref()),
            Entry::Metrics { session, body } => (session.as_str(), Some(body.as_str())),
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
        if let (Entry::Event { record, body, .. }, Some(prepared)) = (entry, prepared) {
            if let Some(rendered) = prepared.view {
                let id = rendered.view.id().to_owned();
                processes.push((rendered.view, prepared.process));
                // Only the final view of a task is materialized. Intermediate
                // states stay in the event log below, in seq order.
                views.insert(id, rendered);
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
        for rendered in views.values() {
            let view = rendered.view;
            let task = &view.descriptor;
            upsert.execute(params![
                task.id,
                rendered.session,
                rendered.seq,
                task.call_id,
                task.parent,
                rendered.kind,
                task.tool,
                rendered.state,
                view.state.terminal(),
                i64::try_from(view.updated_at)?,
                VERSION,
                rendered.body,
            ])?;
        }
    }
    // Only a terminal view adds to the finished set, so the count of stored
    // finished tasks is tracked across batches and the rank query below runs
    // only when the cap is actually crossed, not on every terminal event.
    let mut added = BTreeMap::<&str, usize>::new();
    for rendered in views.values() {
        if rendered.view.state.terminal() {
            *added.entry(rendered.session).or_default() += 1;
        }
    }
    for (session, count) in added {
        let total = match finished_counts.get_mut(session) {
            Some(total) => total,
            None => {
                let stored: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM runtime_tasks WHERE session_id=? AND terminal=1",
                    [session],
                    |row| row.get(0),
                )?;
                finished_counts.insert(session.to_owned(), usize::try_from(stored)?);
                finished_counts.get_mut(session).expect("inserted above")
            }
        };
        *total = total.saturating_add(count);
        if *total > MAX_FINISHED {
            tx.prepare_cached("DELETE FROM runtime_tasks WHERE session_id=? AND terminal=1 AND seq<=(
                SELECT seq FROM runtime_tasks WHERE session_id=? AND terminal=1 ORDER BY seq DESC LIMIT 1 OFFSET ?)")?
                .execute(params![session, session, i64::try_from(MAX_FINISHED)?])?;
            *total = MAX_FINISHED;
        }
    }
    // A process record is part of the recovery state of its task, so it
    // follows the row it references in the same transaction.
    for (view, process) in &processes {
        if let Some(body) = process {
            tx.prepare_cached("INSERT INTO runtime_processes(task_id,body) VALUES(?,?)")?
                .execute(params![view.id(), body])?;
        } else if view.state.terminal() && view.result_ref.is_some() {
            tx.prepare_cached("DELETE FROM runtime_processes WHERE task_id=?")?
                .execute([view.id()])?;
        }
    }
    // One write per session and batch: the final sequence, the high-water
    // process handles and the newest metrics snapshot.
    for (session, state) in &sequences {
        if let Some(body) = bodies.get(*session) {
            tx.prepare_cached(
                "UPDATE runtime_metrics SET seq=?,last_shell=?,last_mcp=?,body=? WHERE session_id=?",
            )?
            .execute(params![state.seq, state.shell, state.mcp, *body, *session])?;
        } else {
            tx.prepare_cached(
                "UPDATE runtime_metrics SET seq=?,last_shell=?,last_mcp=? WHERE session_id=?",
            )?
            .execute(params![state.seq, state.shell, state.mcp, *session])?;
        }
        let seq = u64::try_from(state.seq)?;
        if !state.advanced || seq == 0 {
            continue;
        }
        if seq > MAX_EVENTS as u64 {
            tx.prepare_cached("DELETE FROM runtime_task_events WHERE session_id=? AND seq<=?")?
                .execute(params![session, i64::try_from(seq - MAX_EVENTS as u64)?])?;
        }
    }
    // A subagent save has its own savepoint: one bad save fails alone as it
    // did in its own transaction, while the whole batch still commits once.
    for (index, entry) in entries.iter().enumerate() {
        let Entry::Subagent { job, .. } = entry else {
            continue;
        };
        if outcomes[index].is_some() {
            continue;
        }
        let savepoint = format!("subagent_save_{index}");
        if let Err(error) = tx.execute_batch(&format!("SAVEPOINT {savepoint}")) {
            outcomes[index] = Some(Err(error.into()));
            continue;
        }
        let result = super::write_subagent_in_tx(
            cwd,
            &tx,
            &job.id,
            job.position,
            &job.record,
            &job.transcript,
            job.update.as_ref(),
        );
        outcomes[index] = Some(match result {
            Ok(saved) => match tx.execute_batch(&format!("RELEASE {savepoint}")) {
                Ok(()) => Ok(saved),
                Err(error) => Err(error.into()),
            },
            Err(error) => {
                let _ = tx.execute_batch(&format!("ROLLBACK TO {savepoint}; RELEASE {savepoint}"));
                Err(error)
            }
        });
    }
    tx.commit()?;
    Ok(outcomes)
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
    use super::super::{PreparedTranscript, SubagentJob, SubagentUpdate};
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
            results: ResultQueue::default(),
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
            results: ResultQueue::default(),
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
        commit(
            &mut connection,
            &path,
            "/w",
            &batch.entries,
            &mut BTreeMap::new(),
        )
        .unwrap();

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
        commit(
            &mut connection,
            &path,
            "/w",
            &later.entries,
            &mut BTreeMap::new(),
        )
        .unwrap();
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
        commit(
            &mut connection,
            &path,
            "/w",
            &first.entries,
            &mut BTreeMap::new(),
        )
        .unwrap();
        // seq 2 again, then a valid seq 3: nothing of the batch may land.
        let mut batch = Batch::new(Write::Event(transition("t1", 2, "task.phase", "running")));
        batch.push(Write::Event(transition("t2", 3, "task.queued", "queued")));
        assert!(
            commit(
                &mut connection,
                &path,
                "/w",
                &batch.entries,
                &mut BTreeMap::new()
            )
            .is_err()
        );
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
        commit(
            &mut connection,
            &path,
            "/w",
            &batch.entries,
            &mut BTreeMap::new(),
        )
        .unwrap();
        assert!(rows(&connection, "SELECT task_id FROM runtime_processes").is_empty());
        assert_eq!(
            rows(&connection, "SELECT state FROM runtime_tasks WHERE id='t1'"),
            ["completed"]
        );
        // An attach alone survives, so a crash can still adopt the process.
        let mut running = transition("t2", 3, "task.updated", "running");
        running.process = Some(Box::new(process_record()));
        let batch = Batch::new(Write::Event(running));
        commit(
            &mut connection,
            &path,
            "/w",
            &batch.entries,
            &mut BTreeMap::new(),
        )
        .unwrap();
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
        commit(
            &mut connection,
            &path,
            "/w",
            &batch.entries,
            &mut BTreeMap::new(),
        )
        .unwrap();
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
        // share a window; tool results coalesce separately without a timer.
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

    #[test]
    fn a_flush_barrier_with_queued_writes_waits_briefly_for_company() {
        let event = transition("t1", 1, "task.phase", "running");
        let mut batch = Batch::new(Write::Event(event));
        assert!(!batch.ready);
        let (reply, _response) = oneshot::channel();
        batch.push(Write::Flush(reply));
        assert!(!batch.ready);
        assert!(batch.deadline().unwrap() <= Instant::now() + FLUSH_WINDOW);
        // A barrier with nothing queued ahead of it answers at once.
        let (reply, _response) = oneshot::channel();
        let batch = Batch::new(Write::Flush(reply));
        assert!(batch.ready);
    }

    #[test]
    fn a_subagent_save_fails_alone_without_rolling_back_the_batch() {
        let (_dir, path) = journal_db();
        let mut connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON;
                 CREATE TABLE storage_meta(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE subagents(session_id TEXT, position INTEGER, body TEXT, PRIMARY KEY(session_id,position));
                 CREATE TABLE subagent_transcript_state(session_id TEXT, position INTEGER, version INTEGER, entries INTEGER, generation INTEGER, PRIMARY KEY(session_id,position));
                 CREATE TABLE subagent_transcript_items(session_id TEXT, subagent_position INTEGER, entry_position INTEGER, body TEXT, PRIMARY KEY(session_id,subagent_position,entry_position));",
            )
            .unwrap();
        let event = transition("t1", 1, "task.phase", "running");
        let body = serde_json::to_string(&event.event).unwrap();
        let transcript = || PreparedTranscript {
            len: 0,
            full: true,
            generation: 1,
            entries: Vec::new(),
        };
        let valid = SubagentJob {
            id: "s1".into(),
            position: 0,
            record: "{}".into(),
            transcript: transcript(),
            update: None,
        };
        let invalid = SubagentJob {
            id: "s1".into(),
            position: 1,
            record: "{}".into(),
            transcript: transcript(),
            update: Some(SubagentUpdate {
                packed: Vec::new(),
                from: 1,
                total: 0,
                generation: Some(1),
                merged: Vec::new(),
            }),
        };
        let (ok_reply, _ok_response) = mpsc::sync_channel(1);
        let (bad_reply, _bad_response) = mpsc::sync_channel(1);
        let entries = vec![
            Entry::Event {
                record: event,
                body,
                metrics: None,
            },
            Entry::Subagent {
                job: valid,
                reply: ok_reply,
            },
            Entry::Subagent {
                job: invalid,
                reply: bad_reply,
            },
        ];
        let outcomes =
            commit(&mut connection, &path, "/w", &entries, &mut BTreeMap::new()).unwrap();
        assert!(outcomes[0].is_none());
        assert!(matches!(outcomes[1], Some(Ok(true))));
        assert!(matches!(outcomes[2], Some(Err(_))));
        assert_eq!(
            rows(&connection, "SELECT seq FROM runtime_task_events"),
            ["1"]
        );
        assert_eq!(rows(&connection, "SELECT position FROM subagents"), ["0"]);
    }

    #[test]
    fn results_ready_together_share_one_transaction() {
        let (dir, path) = journal_db();
        let store = store(&dir, &path);
        let mut replies = Vec::new();
        let mut batch = Vec::new();
        for call in ["call_a", "call_b"] {
            let (reply, response) = mpsc::sync_channel(1);
            batch.push(QueuedResult {
                session: "s1".into(),
                scope: -1,
                position: 1,
                call_id: call.into(),
                body: format!("{{\"type\":\"tool_result\",\"tool_use_id\":\"{call}\"}}"),
                reply,
            });
            replies.push(response);
        }
        store.write_results(batch);
        for response in replies {
            response.recv().unwrap().unwrap();
        }
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            rows(
                &connection,
                "SELECT call_id FROM pending_tool_results ORDER BY call_id"
            ),
            ["call_a", "call_b"]
        );
    }

    #[test]
    fn finished_tasks_are_pruned_only_past_the_cap() {
        let (_dir, path) = journal_db();
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let mut counts = BTreeMap::new();
        for index in 1..=MAX_FINISHED + 3 {
            let batch = Batch::new(Write::Event(transition(
                &format!("t{index}"),
                index as u64,
                "task.completed",
                "completed",
            )));
            commit(&mut connection, &path, "/w", &batch.entries, &mut counts).unwrap();
        }
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM runtime_tasks WHERE terminal=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count as usize, MAX_FINISHED);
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
