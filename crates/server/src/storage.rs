//! Desktop sessions. One transaction per snapshot and a bounded runtime journal.
mod runtime;
use std::{
    fs::OpenOptions,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Result, bail, ensure};
use harness_core::{
    llm::Message,
    session::{self, Backend, Meta, Store},
};
use rusqlite::{Connection, OptionalExtension, Row, params};

struct Sqlite {
    db: Arc<Mutex<Connection>>,
    runtime: Arc<harness_core::runtime::RecoveryManager>,
    cwd: String,
}

pub fn open(path: &Path, cwd: String) -> Result<Store> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    let mut db = Connection::open(path)?;
    let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        version <= 1,
        "unsupported Harness database version {version}"
    );
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
        PRAGMA foreign_keys=ON;
        BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS sessions (
            id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL,
            model TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL,
            messages INTEGER NOT NULL, elapsed INTEGER NOT NULL, tool_mode TEXT,
            browser_mode TEXT, archived INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS history ON sessions(cwd, updated DESC, id DESC);
        CREATE TABLE IF NOT EXISTS messages (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            position INTEGER NOT NULL, body TEXT NOT NULL,
            PRIMARY KEY(session_id, position)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS subagents (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            position INTEGER NOT NULL, body TEXT NOT NULL,
            PRIMARY KEY(session_id, position)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS subagent_messages (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            position INTEGER NOT NULL, body TEXT NOT NULL,
            PRIMARY KEY(session_id, position)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS trajectory (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            position INTEGER NOT NULL, body TEXT NOT NULL,
            PRIMARY KEY(session_id, position)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS session_inbox (
            receipt INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            body TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS queued_inputs ON session_inbox(session_id);
        PRAGMA user_version=1;
        COMMIT;",
    )?;
    // Session and artifact tables share user_version=1. Add the new
    // columns in place, including when another workspace process starts at
    // the same time and finishes the migration before this transaction.
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let columns = {
        let mut query = tx.prepare("PRAGMA table_info(sessions)")?;
        let columns = query.query_map([], |row| row.get::<_, String>(1))?;
        columns.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !columns.iter().any(|name| name == "tool_mode") {
        tx.execute("ALTER TABLE sessions ADD COLUMN tool_mode TEXT", [])?;
    }
    if !columns.iter().any(|name| name == "browser_mode") {
        tx.execute("ALTER TABLE sessions ADD COLUMN browser_mode TEXT", [])?;
    }
    if !columns.iter().any(|name| name == "archived") {
        tx.execute(
            "ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !columns.iter().any(|name| name == "project_id") {
        tx.execute("ALTER TABLE sessions ADD COLUMN project_id TEXT", [])?;
    }
    if !columns.iter().any(|name| name == "orchestrator") {
        tx.execute(
            "ALTER TABLE sessions ADD COLUMN orchestrator INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !columns.iter().any(|name| name == "parent_session_id") {
        tx.execute("ALTER TABLE sessions ADD COLUMN parent_session_id TEXT", [])?;
    }
    if !columns.iter().any(|name| name == "interrupted") {
        tx.execute(
            "ALTER TABLE sessions ADD COLUMN interrupted INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !columns.iter().any(|name| name == "system") {
        tx.execute("ALTER TABLE sessions ADD COLUMN system TEXT", [])?;
    }
    if !columns.iter().any(|name| name == "tools") {
        tx.execute("ALTER TABLE sessions ADD COLUMN tools TEXT", [])?;
    }
    if !columns.iter().any(|name| name == "effort") {
        tx.execute("ALTER TABLE sessions ADD COLUMN effort TEXT", [])?;
    }
    if !columns.iter().any(|name| name == "worktree") {
        tx.execute("ALTER TABLE sessions ADD COLUMN worktree TEXT", [])?;
    }
    // Trajectories are stored separately from the conversation, so an older
    // session simply has none. Keep the snapshot transaction above as the
    // schema's commit point, and bring existing databases up in place here.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS trajectory (
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            position INTEGER NOT NULL, body TEXT NOT NULL,
            PRIMARY KEY(session_id, position)
        ) WITHOUT ROWID;",
    )?;
    tx.execute_batch(include_str!("storage/runtime.sql"))?;
    tx.commit()?;
    let db = Arc::new(Mutex::new(db));
    let runtime = runtime::JournalDb::open(path, db.clone(), &cwd)?;
    Ok(Store::with_backend(Sqlite { db, runtime, cwd }))
}

fn meta(row: &Row<'_>) -> rusqlite::Result<Meta> {
    let natural = |key: &str| {
        let value: i64 = row.get(key)?;
        u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, value))
    };
    let tools: Option<String> = row.get("tools")?;
    Ok(Meta {
        id: row.get("id")?,
        archived: row.get("archived")?,
        cwd: row.get("cwd")?,
        title: row.get("title")?,
        model: row.get("model")?,
        system: row.get("system")?,
        tools: tools.and_then(|text| serde_json::from_str(&text).ok()),
        effort: row.get("effort")?,
        tool_mode: row.get("tool_mode")?,
        browser_mode: row.get("browser_mode")?,
        project_id: row.get("project_id")?,
        orchestrator: row.get("orchestrator")?,
        parent_session_id: row.get("parent_session_id")?,
        interrupted: row.get("interrupted")?,
        received: Vec::new(),
        created: natural("created")?,
        updated: natural("updated")?,
        messages: natural("messages")? as usize,
        elapsed: natural("elapsed")?,
        worktree: row
            .get::<_, Option<String>>("worktree")?
            .and_then(|text| serde_json::from_str(&text).ok()),
    })
}

impl Sqlite {
    fn delete(&self, id: &str) -> Result<usize> {
        Ok(self.db.lock().unwrap().execute(
            "DELETE FROM sessions WHERE id=? AND cwd=?",
            params![id, self.cwd],
        )?)
    }

    fn save_range(&self, m: &Meta, slice: &[Message], from: usize, total: usize) -> Result<()> {
        ensure!(m.cwd == self.cwd, "session belongs to another workspace");
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let tools = m.tools.as_ref().map(serde_json::to_string).transpose()?;
        let changed = tx.execute(
            "INSERT INTO sessions(id,cwd,title,model,created,updated,messages,elapsed,tool_mode,browser_mode,project_id,orchestrator,parent_session_id,interrupted,system,tools,effort,worktree)
            VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
            title=excluded.title, model=excluded.model, updated=excluded.updated,
            messages=excluded.messages, elapsed=excluded.elapsed, tool_mode=excluded.tool_mode,
            browser_mode=excluded.browser_mode, project_id=excluded.project_id,
            orchestrator=excluded.orchestrator, parent_session_id=excluded.parent_session_id,
            interrupted=excluded.interrupted, system=excluded.system, tools=excluded.tools,
            effort=excluded.effort, worktree=excluded.worktree WHERE cwd=excluded.cwd",
            params![
                m.id,
                m.cwd,
                m.title,
                m.model,
                i64::try_from(m.created)?,
                i64::try_from(m.updated)?,
                i64::try_from(total)?,
                i64::try_from(m.elapsed)?,
                m.tool_mode,
                m.browser_mode,
                m.project_id,
                m.orchestrator,
                m.parent_session_id,
                m.interrupted,
                m.system,
                tools,
                m.effort,
                m.worktree.as_ref().map(serde_json::to_string).transpose()?
            ],
        )?;
        ensure!(changed == 1, "session id conflict");
        tx.execute(
            "DELETE FROM messages WHERE session_id=? AND position>=?",
            params![m.id, i64::try_from(total)?],
        )?;
        {
            let mut insert = tx.prepare_cached("INSERT INTO messages VALUES (?,?,?)
                ON CONFLICT(session_id,position) DO UPDATE SET body=excluded.body WHERE body<>excluded.body")?;
            for (offset, message) in slice.iter().enumerate() {
                insert.execute(params![
                    m.id,
                    i64::try_from(from + offset)?,
                    session::message_json(message).to_string()
                ])?;
            }
        }
        tx.execute(
            "DELETE FROM pending_tool_results WHERE session_id=? AND scope=-1",
            [&m.id],
        )?;
        for receipt in &m.received {
            tx.execute(
                "DELETE FROM session_inbox WHERE session_id=? AND receipt=?",
                params![m.id, receipt],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

impl Backend for Sqlite {
    fn runtime(&self) -> Option<Arc<harness_core::runtime::RecoveryManager>> {
        Some(self.runtime.clone())
    }
    fn save(&self, m: &Meta, messages: &[Message]) -> Result<()> {
        self.save_range(m, messages, 0, messages.len())
    }

    fn supports_incremental(&self) -> bool {
        true
    }

    fn save_from(&self, m: &Meta, tail: &[Message], from: usize, total: usize) -> Result<()> {
        self.save_range(m, tail, from, total)
    }

    fn enqueue_input(&self, id: &str, content: &[serde_json::Value]) -> Result<Option<i64>> {
        let db = self.db.lock().unwrap();
        let changed = db.execute(
            "INSERT INTO session_inbox(session_id, body) SELECT id, ? FROM sessions WHERE id=?",
            params![serde_json::to_string(content)?, id],
        )?;
        ensure!(changed == 1, "no saved session for pending input");
        Ok(Some(db.last_insert_rowid()))
    }

    fn withdraw_input(&self, id: &str, receipt: i64) -> Result<()> {
        let removed = self.db.lock().unwrap().execute(
            "DELETE FROM session_inbox WHERE session_id=? AND receipt=?",
            params![id, receipt],
        )?;
        ensure!(removed == 1, "pending input is no longer present");
        Ok(())
    }

    fn pending_inputs(&self, id: &str) -> Result<Vec<(i64, Vec<serde_json::Value>)>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT receipt, body FROM session_inbox JOIN sessions ON id=session_id
             WHERE session_id=? ORDER BY receipt",
        )?;
        let mut rows = stmt.query([id])?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next()? {
            pending.push((
                row.get(0)?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            ));
        }
        Ok(pending)
    }

    fn list(&self, cwd: &str) -> Result<Vec<Meta>> {
        ensure!(cwd == self.cwd, "workspace mismatch");
        let db = self.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT * FROM sessions WHERE cwd=? ORDER BY updated DESC, id DESC")?;
        Ok(stmt
            .query_map([cwd], meta)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Reading the other workspaces' headers does not open their sessions:
    /// loading and removing stay limited to this workspace's.
    fn list_all(&self) -> Result<Vec<Meta>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT * FROM sessions ORDER BY updated DESC, id DESC")?;
        Ok(stmt.query_map([], meta)?.collect::<rusqlite::Result<_>>()?)
    }

    fn load(&self, id: &str) -> Result<(Meta, Vec<Message>)> {
        ensure!(!id.is_empty(), "no session id given");
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let mut query = tx.prepare(
            "SELECT * FROM sessions WHERE cwd=?1 AND substr(id,1,length(?2))=?2
            ORDER BY id=?2 DESC LIMIT 2",
        )?;
        let mut matches = query.query_map(params![self.cwd, id], meta)?;
        let Some(m) = matches.next().transpose()? else {
            bail!("no saved session `{id}`")
        };
        ensure!(
            m.id == id || matches.next().is_none(),
            "ambiguous session prefix"
        );
        let mut stmt =
            tx.prepare("SELECT body FROM messages WHERE session_id=? ORDER BY position")?;
        let mut messages = Vec::new();
        for row in stmt.query_map([&m.id], |r| r.get::<_, String>(0))? {
            messages.push(session::parse_message(serde_json::from_str(&row?)?)?);
        }
        ensure!(messages.len() == m.messages, "incomplete session");
        runtime::apply_results(&tx, &m.id, -1, &mut messages)?;
        Ok((m, messages))
    }

    fn set_archived(&self, cwd: &str, id: &str, archived: bool) -> Result<()> {
        ensure!(cwd == self.cwd, "workspace mismatch");
        let changed = self.db.lock().unwrap().execute(
            "UPDATE sessions SET archived=? WHERE id=? AND cwd=?",
            params![archived, id, cwd],
        )?;
        ensure!(changed == 1, "no saved session");
        Ok(())
    }

    fn remove(&self, id: &str) -> Result<()> {
        ensure!(self.delete(id)? == 1, "no saved session");
        Ok(())
    }

    fn clear(&self, id: &str) -> Result<()> {
        self.delete(id)?;
        Ok(())
    }

    fn load_subagents(&self, id: &str) -> Result<Vec<serde_json::Value>> {
        ensure!(!id.is_empty(), "no session id given");
        let db = self.db.lock().unwrap();
        let exists: Option<i64> = db
            .query_row(
                "SELECT 1 FROM sessions WHERE cwd=? AND substr(id,1,length(?))=? LIMIT 1",
                params![self.cwd, id, id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Ok(Vec::new());
        }
        let mut stmt = db.prepare(
            "SELECT body FROM subagents WHERE session_id IN
             (SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=?)
             ORDER BY position",
        )?;
        let mut subagents = Vec::new();
        for row in stmt.query_map(params![self.cwd, id, id], |r| r.get::<_, String>(0))? {
            subagents.push(serde_json::from_str(&row?)?);
        }
        Ok(subagents)
    }

    fn save_subagent(
        &self,
        id: &str,
        position: usize,
        subagent: &serde_json::Value,
        messages: Option<&[Message]>,
    ) -> Result<bool> {
        let position = i64::try_from(position)?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let saved: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sessions WHERE cwd=? AND id=?",
                params![self.cwd, id],
                |row| row.get(0),
            )
            .optional()?;
        if saved.is_none() {
            return Ok(false);
        }
        if let Some(messages) = messages {
            tx.execute(
                "DELETE FROM pending_tool_results WHERE session_id=? AND scope=?",
                params![id, position],
            )?;
            let messages: Vec<_> = messages.iter().map(session::message_json).collect();
            tx.execute(
                "INSERT OR REPLACE INTO subagent_messages VALUES (?,?,?)",
                params![id, position, serde_json::to_string(&messages)?],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO subagents VALUES (?,?,?)",
            params![id, position, subagent.to_string()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    fn load_subagent_messages(&self, id: &str, position: usize) -> Result<Vec<Message>> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let body: Option<String> = tx
            .query_row(
                "SELECT body FROM subagent_messages WHERE position=? AND session_id=
                 (SELECT id FROM sessions WHERE cwd=? AND id=?)",
                params![i64::try_from(position)?, self.cwd, id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(body) = body else {
            return Ok(Vec::new());
        };
        let mut messages = session::parse_messages(&body)?;
        runtime::apply_results(&tx, id, i64::try_from(position)?, &mut messages)?;
        Ok(messages)
    }

    fn clear_subagents(&self, id: &str) -> Result<()> {
        ensure!(id != "", "no session id given");
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM pending_tool_results WHERE scope>=0 AND session_id IN
            (SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=?)",
            params![self.cwd, id, id],
        )?;
        for table in ["subagents", "subagent_messages"] {
            db.execute(
                &format!(
                    "DELETE FROM {table} WHERE session_id IN
                     (SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=?)"
                ),
                params![self.cwd, id, id],
            )?;
        }
        Ok(())
    }

    fn visit_trajectory(&self, id: &str, visit: &mut dyn FnMut(serde_json::Value)) -> Result<()> {
        ensure!(!id.is_empty(), "no session id given");
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT body FROM trajectory
             WHERE session_id=(SELECT id FROM sessions
               WHERE cwd=? AND substr(id,1,length(?))=?
               ORDER BY id=? DESC LIMIT 1)
             ORDER BY position",
        )?;
        let mut rows = stmt.query(params![self.cwd, id, id, id])?;
        while let Some(row) = rows.next()? {
            // A bad row cannot hide later calls or the final reply.
            if let Ok(bytes) = row.get_ref(0)?.as_bytes()
                && let Ok(event) = serde_json::from_slice(bytes)
            {
                visit(event);
            }
        }
        Ok(())
    }

    /// Appends events at the session's next positions. Appending keeps the
    /// write small while a turn runs; an empty slice is a no-op.
    fn append_trajectory(&self, id: &str, events: &[serde_json::Value]) -> Result<()> {
        ensure!(id != "", "no session id given");
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let session: Option<String> = tx
            .query_row(
                "SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=? ORDER BY id=? DESC LIMIT 1",
                params![self.cwd, id, id, id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session) = session else {
            // The first input save may still be in progress. The caller
            // retains this batch and retries it once the session exists.
            bail!("session not yet saved");
        };
        let mut next: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position)+1,0) FROM trajectory WHERE session_id=?",
            params![session],
            |row| row.get(0),
        )?;
        {
            let mut insert = tx.prepare_cached("INSERT INTO trajectory VALUES (?,?,?)")?;
            for event in events {
                insert.execute(params![session, next, event.to_string()])?;
                next += 1;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn save_trajectory(&self, id: &str, events: &[serde_json::Value]) -> Result<()> {
        ensure!(id != "", "no session id given");
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let session: Option<String> = tx
            .query_row(
                "SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=? ORDER BY id=? DESC LIMIT 1",
                params![self.cwd, id, id, id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session) = session else {
            return Ok(());
        };
        tx.execute(
            "DELETE FROM trajectory WHERE session_id=?",
            params![session],
        )?;
        {
            let mut insert = tx.prepare_cached("INSERT INTO trajectory VALUES (?,?,?)")?;
            for (position, event) in events.iter().enumerate() {
                insert.execute(params![
                    session,
                    i64::try_from(position)?,
                    event.to_string()
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn clear_trajectory(&self, id: &str) -> Result<()> {
        ensure!(id != "", "no session id given");
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM trajectory WHERE session_id IN
             (SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=?)",
            params![self.cwd, id, id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod trajectory_tests {
    use super::*;
    use serde_json::{Value, json};

    fn temp_db() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.db");
        (dir, path)
    }

    fn meta(id: &str, cwd: &str) -> Meta {
        Meta {
            id: id.into(),
            archived: false,
            cwd: cwd.into(),
            title: "t".into(),
            model: "m".into(),
            system: None,
            tools: None,
            effort: None,
            tool_mode: None,
            browser_mode: None,
            project_id: None,
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 1,
            updated: 1,
            messages: 0,
            elapsed: 0,
            worktree: None,
        }
    }

    fn events() -> Vec<Value> {
        vec![
            json!({"type": "user", "text": "hi"}),
            json!({"type": "tool_call", "id": "t1", "name": "bash"}),
            // Future observer fields stay opaque.
            json!({"type": "usage", "at": 1700000000, "duration_ms": 42, "usage": {"input": 3}}),
        ]
    }

    fn save_session(store: &Store, id: &str) {
        store
            .save(
                &meta(id, "/w"),
                &[Message::user(vec![json!({"type": "text", "text": "hi"})])],
            )
            .unwrap();
    }

    #[test]
    fn session_setup_round_trips() {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into()).unwrap();
        let mut m = meta("setup", "/w");
        m.system = Some("cached system".into());
        m.tools = Some(vec!["read".into(), "bash".into()]);
        m.effort = Some("high".into());
        let message = Message::user(vec![json!({"type": "text", "text": "hi"})]);
        store.save(&m, std::slice::from_ref(&message)).unwrap();
        let (loaded, messages) = store.load("setup").unwrap();
        assert_eq!(loaded.system, m.system);
        assert_eq!(loaded.tools, m.tools);
        assert_eq!(loaded.effort, m.effort);
        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn trajectory_round_trips_and_appends() {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into()).unwrap();
        assert!(store.load_trajectory("abc").unwrap().is_empty());
        save_session(&store, "abc");
        store.save_trajectory("abc", &events()).unwrap();
        assert_eq!(store.load_trajectory("abc").unwrap(), events());
        assert_eq!(store.load_trajectory("a").unwrap(), events());
        store
            .append_trajectory("abc", &[json!({"type": "done"})])
            .unwrap();
        let all = store.load_trajectory("abc").unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[3]["type"], "done");
        // Replacing drops earlier rows.
        store.save_trajectory("abc", &events()[..1]).unwrap();
        assert_eq!(
            store.load_trajectory("abc").unwrap(),
            events()[..1].to_vec()
        );
        // Empty clears.
        store.save_trajectory("abc", &[]).unwrap();
        assert!(store.load_trajectory("abc").unwrap().is_empty());
        // Clearing a missing session is harmless.
        store.clear_trajectory("missing").unwrap();
        assert!(store.load_trajectory("missing").unwrap().is_empty());
    }

    #[test]
    fn trajectory_is_cascaded_on_remove_and_clear() {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into()).unwrap();
        save_session(&store, "one");
        save_session(&store, "two");
        store.save_trajectory("one", &events()).unwrap();
        store.save_trajectory("two", &events()).unwrap();
        store.clear("one").unwrap();
        assert!(store.load_trajectory("one").unwrap().is_empty());
        let db = Connection::open(&path).unwrap();
        let remaining: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM trajectory WHERE session_id=?",
                params!["one"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
        drop(db);
        // A cleared session's rows are gone, the other's remain.
        assert_eq!(store.load_trajectory("two").unwrap().len(), 3);

        // remove uses the same delete path and therefore also cascades.
        save_session(&store, "three");
        store.save_trajectory("three", &events()).unwrap();
        assert_eq!(store.load_trajectory("three").unwrap().len(), 3);
        store.remove("three").unwrap();
        let db = Connection::open(&path).unwrap();
        let remaining: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM trajectory WHERE session_id='three'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn trajectory_skips_malformed_rows() {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into()).unwrap();
        save_session(&store, "abc");
        let db = Connection::open(&path).unwrap();
        db.execute(
            "INSERT INTO trajectory VALUES ('abc',0,?)",
            params![events()[0].to_string()],
        )
        .unwrap();
        db.execute("INSERT INTO trajectory VALUES ('abc',1,'not json')", [])
            .unwrap();
        db.execute(
            "INSERT INTO trajectory VALUES ('abc',2,?)",
            params![events()[1].to_string()],
        )
        .unwrap();
        drop(db);
        assert_eq!(
            store.load_trajectory("abc").unwrap(),
            events()[..2].to_vec()
        );
    }

    #[test]
    fn old_database_gets_the_trajectory_table_on_open() {
        let (_dir, path) = temp_db();
        // An older database: the pre-trajectory schema, with one session.
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "PRAGMA journal_mode=WAL;
                CREATE TABLE sessions (
                    id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL,
                    model TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL,
                    messages INTEGER NOT NULL, elapsed INTEGER NOT NULL
                );
                CREATE TABLE messages (
                    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                    position INTEGER NOT NULL, body TEXT NOT NULL,
                    PRIMARY KEY(session_id, position)
                ) WITHOUT ROWID;
                INSERT INTO sessions VALUES ('old','/w','t','m',1,1,0,0);
                PRAGMA user_version=1;",
            )
            .unwrap();
            let has: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='trajectory'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(has, 0);
        }
        let store = open(&path, "/w".into()).unwrap();
        let (old, _) = store.load("old").unwrap();
        assert!(old.system.is_none());
        assert!(old.tools.is_none());
        assert!(old.effort.is_none());
        assert!(store.load_trajectory("old").unwrap().is_empty());
        store.save_trajectory("old", &events()).unwrap();
        assert_eq!(store.load_trajectory("old").unwrap(), events());
        // Re-opening an already migrated database keeps the rows.
        let reopened = open(&path, "/w".into()).unwrap();
        assert_eq!(reopened.load_trajectory("old").unwrap(), events());
        let db = Connection::open(&path).unwrap();
        let version: u32 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 1);
    }

    #[test]
    fn old_database_gets_worktree_column_and_runtime_worktrees_on_open() {
        let (_dir, path) = temp_db();
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "PRAGMA journal_mode=WAL;
                CREATE TABLE sessions (
                    id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL,
                    model TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL,
                    messages INTEGER NOT NULL, elapsed INTEGER NOT NULL
                );
                CREATE TABLE messages (
                    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                    position INTEGER NOT NULL, body TEXT NOT NULL,
                    PRIMARY KEY(session_id, position)
                ) WITHOUT ROWID;
                INSERT INTO sessions VALUES ('old','/w','t','m',1,1,0,0);
                PRAGMA user_version=1;",
            )
            .unwrap();
        }
        let store = open(&path, "/w".into()).unwrap();
        // Older sessions simply have no saved worktree.
        let (old, _) = store.load("old").unwrap();
        assert_eq!(old.worktree, None);
        // Saving a worktree checkout round-trips through the migrated column.
        let mut with_worktree = meta("work", "/w");
        with_worktree.worktree = Some(json!({
            "branch": "harness/auto-1",
            "dir": "/tmp/worktrees/repo-auto-1",
            "own_branch": "harness/auto-1",
            "repo": "/w",
            "base": "a".repeat(40),
            "reason": "automatic",
            "report": {"kept": true, "conflicts": []}
        }));
        store
            .save(
                &with_worktree,
                &[Message::user(vec![json!({"type": "text", "text": "hi"})])],
            )
            .unwrap();
        let (loaded, _) = store.load("work").unwrap();
        assert_eq!(loaded.worktree.as_ref().unwrap()["reason"], "automatic");
        assert!(loaded.worktree.as_ref().unwrap()["report"].is_object());
        let db = Connection::open(&path).unwrap();
        let has: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='runtime_worktrees'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has, 1);
        let has_column: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name='worktree'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_column, 1);
    }
}
