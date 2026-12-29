//! One bounded writer per backend. No task or session mutex is acquired on
//! the writer thread. A crashed writer must never be mistaken for a commit.
use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions, TryLockError};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, SyncSender},
};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use harness_core::runtime::{
    MAX_EVENTS, MAX_FINISHED, Metrics, RecoveryManager, TaskEvent, VERSION,
    store::{StoredSession, TaskStore, Transition},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use tokio::sync::oneshot;

enum Write {
    Event(Transition),
    Metrics(String, Box<Metrics>),
    Flush(oneshot::Sender<Result<()>>),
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
                    let mut changes = vec![first];
                    changes.extend(queue.try_iter().take(127));
                    if !changes.iter().all(|w| matches!(w, Write::Flush(_)))
                        && let Err(e) = commit(&mut connection, &workspace, &changes)
                    {
                        eprintln!("runtime journal write failed: {e:#}");
                        error = Some(format!("{e:#}"));
                    }
                    for change in changes {
                        if let Write::Flush(reply) = change {
                            let _ = reply.send(match &error {
                                None => Ok(()),
                                Some(error) => {
                                    Err(anyhow::anyhow!("runtime journal write failed: {error}"))
                                }
                            });
                        }
                    }
                }
            })?;
        Ok(Arc::new(RecoveryManager::new(Arc::new(Self {
            db,
            leases,
            cwd: cwd.to_owned(),
            writer,
        }))))
    }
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

fn commit(db: &mut Connection, cwd: &str, changes: &[Write]) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut latest = BTreeMap::<&str, u64>::new();
    for change in changes {
        let (session, metrics) = match change {
            Write::Flush(_) => continue,
            Write::Event(record) => (record.event.session_id.as_str(), record.metrics.as_deref()),
            Write::Metrics(id, metrics) => (id.as_str(), Some(metrics.as_ref())),
        };
        // A deleted or rewound conversation must not be resurrected by an
        // in-flight callback. The session store creates the row first.
        if !latest.contains_key(session) {
            let present: bool = tx
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=? AND cwd=?)")?
                .query_row(params![session, cwd], |r| r.get(0))?;
            if !present {
                continue;
            }
            tx.prepare_cached("INSERT OR IGNORE INTO runtime_metrics(session_id) VALUES (?)")?
                .execute([session])?;
            latest.insert(session, 0);
        }
        if let Write::Event(record) = change {
            append(&tx, &record.event)?;
            if let Some(view) = &record.event.task {
                if let Some(process) = &record.process {
                    tx.prepare_cached("INSERT INTO runtime_processes(task_id,body) VALUES(?,?)")?
                        .execute(params![view.id(), serde_json::to_string(process)?])?;
                } else if view.state.terminal() && view.result_ref.is_some() {
                    tx.prepare_cached("DELETE FROM runtime_processes WHERE task_id=?")?
                        .execute([view.id()])?;
                }
            }
            latest.insert(session, record.event.seq);
        }
        if let Some(metrics) = metrics {
            tx.prepare_cached("UPDATE runtime_metrics SET body=? WHERE session_id=?")?
                .execute(params![serde_json::to_string(metrics)?, session])?;
        }
    }
    for (id, seq) in latest {
        if seq == 0 {
            continue;
        }
        if seq > MAX_EVENTS as u64 {
            tx.prepare_cached("DELETE FROM runtime_task_events WHERE session_id=? AND seq<=?")?
                .execute(params![id, i64::try_from(seq - MAX_EVENTS as u64)?])?;
        }
        if seq > MAX_FINISHED as u64 {
            tx.prepare_cached("DELETE FROM runtime_tasks WHERE session_id=? AND terminal=1 AND seq<=(
                SELECT seq FROM runtime_tasks WHERE session_id=? AND terminal=1 ORDER BY seq DESC LIMIT 1 OFFSET ?)")?
                .execute(params![id, id, i64::try_from(MAX_FINISHED)?])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn append(tx: &Transaction<'_>, event: &TaskEvent) -> Result<()> {
    let id = &event.session_id;
    let seq = i64::try_from(event.seq)?;
    let at = i64::try_from(event.at)?;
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
    let changed = tx
        .prepare_cached(
            "UPDATE runtime_metrics SET seq=?,last_shell=max(last_shell,?),last_mcp=max(last_mcp,?)
        WHERE session_id=? AND seq<?",
        )?
        .execute(params![seq, number("shell_"), number("mcp_"), id, seq])?;
    ensure!(changed == 1, "runtime event sequence conflict");
    if let Some(view) = &event.task {
        let task = &view.descriptor;
        tx.prepare_cached("INSERT INTO runtime_tasks(id,session_id,seq,call_id,parent_id,kind,tool,state,terminal,updated_at,schema_version,body)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET seq=excluded.seq,kind=excluded.kind,
            state=excluded.state,terminal=excluded.terminal,updated_at=excluded.updated_at,body=excluded.body
            WHERE session_id=excluded.session_id")?.execute(params![
                task.id,id,seq,task.call_id,task.parent,serde_json::to_value(task.kind)?.as_str(),task.tool,
                serde_json::to_value(view.state)?.as_str(),view.state.terminal(),i64::try_from(view.updated_at)?,VERSION,serde_json::to_string(view)?])?;
    }
    tx.prepare_cached(
        "INSERT INTO runtime_task_events(session_id,seq,task_id,at,type,body) VALUES(?,?,?,?,?,?)",
    )?
    .execute(params![
        id,
        seq,
        event.task.as_ref().map(|t| t.id()),
        at,
        event.event_type,
        serde_json::to_string(event)?
    ])?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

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
}
