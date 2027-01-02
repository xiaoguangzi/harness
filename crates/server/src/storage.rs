//! Desktop sessions. One transaction per snapshot and a bounded runtime journal.
mod media;
mod runtime;
use media::Packed;
use std::{
    fs::OpenOptions,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex, mpsc},
};

use anyhow::{Result, bail, ensure};
use harness_core::{
    llm::Message,
    session::{self, Backend, Meta, Store, TranscriptWrite},
};
use rusqlite::{Connection, OptionalExtension, Row, params};

struct Sqlite {
    db: Arc<Mutex<Connection>>,
    runtime: Arc<harness_core::runtime::RecoveryManager>,
    cwd: String,
    writer: mpsc::SyncSender<runtime::Write>,
}

/// A subagent save on its way to the shared runtime writer. It rides the
/// same micro-batch as runtime events, so saves of several subagents in one
/// round share a transaction, and a save whose batch has no other write
/// still commits within the ordinary window.
struct SubagentWrite {
    job: SubagentJob,
    reply: mpsc::SyncSender<Result<bool>>,
}

/// One subagent save, with everything that depends only on the arguments
/// already encoded so the transaction keeps only checks and writes.
struct SubagentJob {
    id: String,
    position: i64,
    record: String,
    transcript: PreparedTranscript,
    update: Option<SubagentUpdate>,
}

struct SubagentUpdate {
    packed: Vec<Packed>,
    from: usize,
    total: usize,
    /// `None` lets the backend number this save's generation itself.
    generation: Option<i64>,
    /// (message position, tool call id) pairs whose real result is in the
    /// saved conversation now, so their pending row can be dropped.
    merged: Vec<(i64, String)>,
}

struct PreparedTranscript {
    len: usize,
    full: bool,
    generation: i64,
    /// Entries to write, already packed and JSON-encoded.
    entries: Vec<(i64, Packed)>,
}

impl PreparedTranscript {
    fn new(write: &TranscriptWrite) -> Result<Self> {
        let entries = write
            .entries
            .iter()
            .map(|(index, entry)| Ok((i64::try_from(*index)?, Packed::new(entry.clone()))))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            len: write.len,
            full: write.full,
            generation: i64::try_from(write.generation)?,
            entries,
        })
    }
}

const SUBAGENT_ITEMS_VERSION: i64 = 2;
const SUBAGENT_TRANSCRIPT_VERSION: i64 = 2;

/// Every table whose rows reference media keeps a link that holds the payload
/// alive. A release trigger must know all of them, or a payload still used by
/// a table it does not look at would be dropped.
const MEDIA_LINK_TABLES: [&str; 3] = [
    "session_media_links",
    "subagent_message_media",
    "subagent_transcript_media",
];

/// Releases a payload when the last link that kept it alive is gone. Each is
/// deleted with its owner row; see `release_triggers`.
const MEDIA_RELEASE_TRIGGERS: [(&str, &str); 3] = [
    (
        "media_release",
        "CREATE TRIGGER IF NOT EXISTS media_release AFTER DELETE ON session_media_links BEGIN
            DELETE FROM session_media WHERE session_id=OLD.session_id AND digest=OLD.digest
            AND NOT EXISTS (SELECT 1 FROM session_media_links WHERE session_id=OLD.session_id AND digest=OLD.digest)
            AND NOT EXISTS (SELECT 1 FROM subagent_message_media WHERE session_id=OLD.session_id AND digest=OLD.digest)
            AND NOT EXISTS (SELECT 1 FROM subagent_transcript_media WHERE session_id=OLD.session_id AND digest=OLD.digest);
        END;",
    ),
    (
        "subagent_message_media_link_release",
        "CREATE TRIGGER IF NOT EXISTS subagent_message_media_link_release AFTER DELETE ON subagent_message_media BEGIN
            DELETE FROM session_media WHERE session_id=OLD.session_id AND digest=OLD.digest
            AND NOT EXISTS (SELECT 1 FROM session_media_links WHERE session_id=OLD.session_id AND digest=OLD.digest)
            AND NOT EXISTS (SELECT 1 FROM subagent_message_media WHERE session_id=OLD.session_id AND digest=OLD.digest)
            AND NOT EXISTS (SELECT 1 FROM subagent_transcript_media WHERE session_id=OLD.session_id AND digest=OLD.digest);
        END;",
    ),
    (
        "subagent_transcript_media_link_release",
        "CREATE TRIGGER IF NOT EXISTS subagent_transcript_media_link_release AFTER DELETE ON subagent_transcript_media BEGIN
            DELETE FROM session_media WHERE session_id=OLD.session_id AND digest=OLD.digest
            AND NOT EXISTS (SELECT 1 FROM session_media_links WHERE session_id=OLD.session_id AND digest=OLD.digest)
            AND NOT EXISTS (SELECT 1 FROM subagent_message_media WHERE session_id=OLD.session_id AND digest=OLD.digest)
            AND NOT EXISTS (SELECT 1 FROM subagent_transcript_media WHERE session_id=OLD.session_id AND digest=OLD.digest);
        END;",
    ),
];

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
    db.busy_timeout(std::time::Duration::from_secs(5))?;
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
            messages INTEGER NOT NULL, elapsed INTEGER NOT NULL,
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
    tx.execute_batch(include_str!("storage/media.sql"))?;
    release_triggers(&tx)?;
    tx.commit()?;
    let db = Arc::new(Mutex::new(db));
    let (runtime, writer) = runtime::JournalDb::open(path, db.clone(), &cwd)?;
    Ok(Store::with_backend(Sqlite {
        db,
        runtime,
        cwd,
        writer,
    }))
}

/// Creates the media release triggers, replacing an older database's
/// definition that did not check every table linking a payload yet: removing
/// a link it knew must not release bytes another still references.
fn release_triggers(tx: &Connection) -> Result<()> {
    for (name, sql) in MEDIA_RELEASE_TRIGGERS {
        let stored: Option<String> = tx
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        let outdated =
            stored.is_some_and(|sql| !MEDIA_LINK_TABLES.iter().all(|table| sql.contains(table)));
        if outdated {
            tx.execute_batch(&format!("DROP TRIGGER {name}"))?;
        }
        tx.execute_batch(sql)?;
    }
    Ok(())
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
    /// Hands a prepared save to the shared writer and waits for its commit.
    /// Several saves ready together ride one transaction, which also carries
    /// the runtime events committing at that time.
    fn submit_subagent(&self, job: SubagentJob) -> Result<bool> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .send(runtime::Write::Subagent(SubagentWrite { job, reply }))
            .map_err(|_| anyhow::anyhow!("runtime writer stopped"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("lost subagent save acknowledgement"))?
    }
}

fn write_subagent_in_tx(
    cwd: &str,
    tx: &Connection,
    id: &str,
    position: i64,
    record: &str,
    transcript: &PreparedTranscript,
    update: Option<&SubagentUpdate>,
) -> Result<bool> {
    let saved: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM sessions WHERE cwd=? AND id=?",
            params![cwd, id],
            |row| row.get(0),
        )
        .optional()?;
    if saved.is_none() {
        return Ok(false);
    }
    if let Some(update) = update {
        let from = update.from;
        let total = update.total;
        ensure!(
            from <= total && update.packed.len() == total - from,
            "invalid subagent save"
        );
        let state: Option<(i64, i64, i64)> = tx
            .query_row(
                "SELECT version, messages, generation FROM subagent_message_state
                     WHERE session_id=? AND position=?",
                params![id, position],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let requested_generation = update.generation;
        let mut generation = requested_generation.unwrap_or(1);
        let had_state = match state {
            Some((version, stored_total, current_generation)) => {
                ensure!(
                    version == SUBAGENT_ITEMS_VERSION,
                    "unsupported subagent message storage version {version}"
                );
                if requested_generation.is_none() {
                    generation = current_generation.saturating_add(1);
                }
                if from > 0 {
                    ensure!(
                        stored_total >= i64::try_from(from)?,
                        "incremental subagent save needs {from} saved messages, only {stored_total} stored"
                    );
                    ensure_prefix(tx, id, position, from)?;
                }
                true
            }
            None => false,
        };
        if !had_state {
            let has_legacy: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM subagent_messages WHERE session_id=? AND position=?)",
                params![id, position],
                |row| row.get(0),
            )?;
            if has_legacy {
                let migrated = migrate_legacy(tx, id, position, generation)?;
                if from > 0 {
                    ensure!(
                        migrated >= from,
                        "incremental subagent save prefix is longer than the migrated history"
                    );
                    ensure_prefix(tx, id, position, from)?;
                }
            } else {
                ensure!(
                    from == 0,
                    "incremental subagent save has no saved prefix to append to"
                );
            }
        }
        tx.execute(
            "DELETE FROM subagent_message_items
                 WHERE session_id=? AND subagent_position=? AND message_position>=?",
            params![id, position, i64::try_from(total)?],
        )?;
        {
            let mut insert = tx.prepare_cached(
                    "INSERT INTO subagent_message_items(session_id,subagent_position,message_position,body)
                     VALUES (?,?,?,?)
                     ON CONFLICT(session_id,subagent_position,message_position)
                     DO UPDATE SET body=excluded.body WHERE body<>excluded.body",
                )?;
            for (offset, item) in update.packed.iter().enumerate() {
                let message_position = i64::try_from(from + offset)?;
                if insert.execute(params![id, position, message_position, item.body])? != 0 {
                    item.link_item(tx, id, position, message_position)?;
                }
            }
        }
        tx.execute(
            "INSERT INTO subagent_message_state(session_id,position,version,messages,generation)
                 VALUES (?,?,?,?,?)
                 ON CONFLICT(session_id,position) DO UPDATE SET
                    version=excluded.version, messages=excluded.messages,
                    generation=excluded.generation",
            params![
                id,
                position,
                SUBAGENT_ITEMS_VERSION,
                i64::try_from(total)?,
                generation
            ],
        )?;
        cleanup_merged_results_prepared(tx, id, position, from, total, &update.merged)?;
    }
    // The transcript is stored row by row, apart from this record, so a
    // status change no longer rewrites it. A legacy record still holding
    // it inline is migrated here, before the record above replaces it.
    write_transcript(tx, id, position, transcript)?;
    tx.execute(
        "INSERT INTO subagents(session_id,position,body) VALUES (?,?,?)
             ON CONFLICT(session_id,position) DO UPDATE SET body=excluded.body
             WHERE body<>excluded.body",
        params![id, position, record],
    )?;
    Ok(true)
}

/// Before the first new-format save touches an existing database, keep a
/// consistent copy for rolling back to a client that only knows the
/// legacy snapshot shapes: a subagent saved before them has its
/// conversation in `subagent_messages`, its transcript inline in its
/// record, or both.
fn backup_before_migration(
    db: &Connection,
    path: &Path,
    cwd: &str,
    id: &str,
    position: i64,
    messages: bool,
) -> Result<()> {
    let done: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM storage_meta WHERE key='subagent_items_backup')",
        [],
        |row| row.get(0),
    )?;
    if done {
        return Ok(());
    }
    let legacy_messages: bool = messages
        && db.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM subagent_messages m JOIN sessions s ON s.id=m.session_id
                WHERE s.cwd=? AND s.id=? AND m.position=?
                  AND NOT EXISTS(
                    SELECT 1 FROM subagent_message_state st
                    WHERE st.session_id=? AND st.position=? AND st.version=?
                  )
             )",
            params![cwd, id, position, id, position, SUBAGENT_ITEMS_VERSION],
            |row| row.get(0),
        )?;
    let legacy_record: bool = db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM subagents r JOIN sessions s ON s.id=r.session_id
            WHERE s.cwd=? AND s.id=? AND r.position=?
              AND NOT EXISTS(
                SELECT 1 FROM subagent_transcript_state st
                WHERE st.session_id=? AND st.position=?
              )
         )",
        params![cwd, id, position, id, position],
        |row| row.get(0),
    )?;
    if legacy_messages || legacy_record {
        ensure_backup(db, path)?;
    }
    Ok(())
}

/// Keeps a consistent copy of the database once, before the first save in
/// the per-item formats rewrites a legacy subagent.
fn ensure_backup(db: &Connection, path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("data.db");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_secs())
        .unwrap_or_default();
    let backup = path.with_file_name(format!(
        "{name}.pre-subagent-items-{stamp}-{}.bak",
        std::process::id()
    ));
    let escaped = backup.to_string_lossy().replace('\'', "''");
    db.execute_batch(&format!("VACUUM INTO '{escaped}'"))?;
    db.execute(
        "INSERT OR REPLACE INTO storage_meta(key,value) VALUES ('subagent_items_backup',?1)",
        params![backup.to_string_lossy()],
    )?;
    Ok(())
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
        // A full fallback can include the whole transcript. Encode it before
        // reserving the WAL writer so other sessions can keep making progress.
        let tools = m.tools.as_ref().map(serde_json::to_string).transpose()?;
        let worktree = m.worktree.as_ref().map(serde_json::to_string).transpose()?;
        let bodies: Vec<_> = slice
            .iter()
            .map(|m| Packed::new(session::message_json(m)))
            .collect();
        let mut db = self.db.lock().unwrap();
        retry_busy(|| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "INSERT INTO sessions(id,cwd,title,model,created,updated,messages,elapsed,browser_mode,project_id,orchestrator,parent_session_id,interrupted,system,tools,effort,worktree)
                VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
                title=excluded.title, model=excluded.model, updated=excluded.updated,
                messages=excluded.messages, elapsed=excluded.elapsed,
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
                    m.browser_mode,
                    m.project_id,
                    m.orchestrator,
                    m.parent_session_id,
                    m.interrupted,
                    m.system,
                    tools,
                    m.effort,
                    worktree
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
                for (offset, body) in bodies.iter().enumerate() {
                    let pos = i64::try_from(from + offset)?;
                    if insert.execute(params![m.id, pos, body.body])? != 0 {
                        body.link(&tx, &m.id, "message", pos)?;
                    }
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
        })
    }
}

// Retry only short-lived SQLITE_BUSY failures (including BUSY_SNAPSHOT).
// Each attempt drops its transaction first. Don't repeat a full busy timeout.
fn retry_busy(mut write: impl FnMut() -> Result<()>) -> Result<()> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    for delay in [10, 40, 100] {
        let Err(error) = write() else { return Ok(()) };
        if start.elapsed() >= Duration::from_secs(1)
            || error
                .downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code())
                != Some(rusqlite::ErrorCode::DatabaseBusy)
        {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(delay));
    }
    write()
}

fn ensure_prefix(tx: &Connection, id: &str, position: i64, from: usize) -> Result<()> {
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM subagent_message_items
         WHERE session_id=? AND subagent_position=? AND message_position<?",
        params![id, position, i64::try_from(from)?],
        |row| row.get(0),
    )?;
    ensure!(
        count as usize == from,
        "incremental subagent save prefix has holes"
    );
    Ok(())
}

fn load_items_in_tx(
    db: &Connection,
    id: &str,
    position: i64,
    expected: usize,
) -> Result<Vec<Message>> {
    let mut stmt = db.prepare(
        "SELECT message_position, body FROM subagent_message_items
         WHERE session_id=? AND subagent_position=? ORDER BY message_position",
    )?;
    let rows = stmt.query_map(params![id, position], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut messages = Vec::with_capacity(expected);
    for row in rows {
        let (message_position, body) = row?;
        ensure!(
            message_position == i64::try_from(messages.len())?,
            "incomplete subagent messages"
        );
        let value = media::restore_item(
            db,
            id,
            position,
            message_position,
            serde_json::from_str(&body)?,
        )?;
        messages.push(session::parse_message(value)?);
    }
    ensure!(messages.len() == expected, "incomplete subagent messages");
    Ok(messages)
}

fn placeholder_result(block: &serde_json::Value) -> bool {
    let missing = harness_core::agent::MISSING_RESULT;
    block["content"].as_str() == Some(missing)
        || block["content"].as_array().is_some_and(|items| {
            items.len() == 1
                && items[0]["type"] == "text"
                && items[0]["text"].as_str() == Some(missing)
        })
}

/// The tool calls whose real result appears in `value`, the JSON of the
/// message saved at `position`. Computed before the transaction so cleanup
/// does not parse stored JSON inside it.
fn merged_results(value: &serde_json::Value, position: usize) -> Result<Vec<(i64, String)>> {
    let Some(blocks) = value["content"].as_array() else {
        return Ok(Vec::new());
    };
    let position = i64::try_from(position)?;
    let mut merged = Vec::new();
    for block in blocks {
        if block["type"] != "tool_result" || placeholder_result(block) {
            continue;
        }
        if let Some(call_id) = block["tool_use_id"].as_str() {
            merged.push((position, call_id.to_owned()));
        }
    }
    Ok(merged)
}

/// Drops pending tool results for the merged results this save just wrote.
/// Every position in `from..total` is rewritten by the save, so the calls
/// found in those messages are exactly the rows that may be released.
fn cleanup_merged_results_prepared(
    tx: &Connection,
    id: &str,
    position: i64,
    from: usize,
    total: usize,
    merged: &[(i64, String)],
) -> Result<()> {
    if from >= total || merged.is_empty() {
        return Ok(());
    }
    let from = i64::try_from(from)?;
    let total = i64::try_from(total)?;
    let mut delete = tx.prepare_cached(
        "DELETE FROM pending_tool_results
         WHERE session_id=? AND scope=? AND position=? AND call_id=?",
    )?;
    for (message_position, call_id) in merged {
        if *message_position >= from && *message_position < total {
            delete.execute(params![id, position, message_position, call_id])?;
        }
    }
    Ok(())
}

/// Deletes pending tool results only after their exact message item was
/// persisted with the merged result: session, subagent position, message
/// position and tool call id must all match.
fn cleanup_merged_results(
    tx: &Connection,
    id: &str,
    position: i64,
    from: usize,
    total: usize,
) -> Result<()> {
    if from >= total {
        return Ok(());
    }
    let pending: Vec<(i64, String)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT position, call_id FROM pending_tool_results
             WHERE session_id=? AND scope=? AND position>=? AND position<?",
        )?;
        let rows = stmt.query_map(
            params![id, position, i64::try_from(from)?, i64::try_from(total)?],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (message_position, call_id) in pending {
        let body: Option<String> = tx
            .query_row(
                "SELECT body FROM subagent_message_items
                 WHERE session_id=? AND subagent_position=? AND message_position=?",
                params![id, position, message_position],
                |row| row.get(0),
            )
            .optional()?;
        let Some(body) = body else { continue };
        let value: serde_json::Value = serde_json::from_str(&body)?;
        let merged = value["content"].as_array().is_some_and(|blocks| {
            blocks.iter().any(|block| {
                block["type"] == "tool_result"
                    && block["tool_use_id"].as_str() == Some(call_id.as_str())
                    && !placeholder_result(block)
            })
        });
        if merged {
            let removed = tx.execute(
                "DELETE FROM pending_tool_results
                 WHERE session_id=? AND scope=? AND position=? AND call_id=?",
                params![id, position, message_position, call_id],
            )?;
            ensure!(removed == 1, "pending tool result vanished during merge");
        }
    }
    Ok(())
}

fn migrate_legacy(tx: &Connection, id: &str, position: i64, generation: i64) -> Result<usize> {
    let body: String = tx.query_row(
        "SELECT body FROM subagent_messages WHERE session_id=? AND position=?",
        params![id, position],
        |row| row.get(0),
    )?;
    let old: serde_json::Value = serde_json::from_str(&body)?;
    let serde_json::Value::Array(values) = old else {
        bail!("invalid subagent messages")
    };
    let restored = media::restore(tx, id, "child", position, serde_json::Value::Array(values))?;
    let serde_json::Value::Array(restored) = restored else {
        bail!("invalid subagent messages")
    };
    let mut messages = restored
        .into_iter()
        .map(session::parse_message)
        .collect::<Result<Vec<_>>>()?;
    runtime::apply_results(tx, id, position, &mut messages)?;
    let count = messages.len();
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO subagent_message_items(session_id,subagent_position,message_position,body)
             VALUES (?,?,?,?)",
        )?;
        for (index, message) in messages.iter().enumerate() {
            let item = Packed::new(session::message_json(message));
            let message_position = i64::try_from(index)?;
            insert.execute(params![id, position, message_position, item.body])?;
            item.link_item(tx, id, position, message_position)?;
        }
    }
    // Verify the new rows reproduce the legacy conversation before removing
    // the old snapshot or switching the stored version.
    let loaded = load_items_in_tx(tx, id, position, count)?;
    ensure!(loaded.len() == count, "subagent migration count mismatch");
    for (index, (want, got)) in messages.iter().zip(loaded.iter()).enumerate() {
        ensure!(
            session::message_json(want) == session::message_json(got),
            "subagent migration changed message {index}"
        );
    }
    tx.execute(
        "INSERT INTO subagent_message_state(session_id,position,version,messages,generation)
         VALUES (?,?,?,?,?)
         ON CONFLICT(session_id,position) DO UPDATE SET
            version=excluded.version, messages=excluded.messages,
            generation=excluded.generation",
        params![
            id,
            position,
            SUBAGENT_ITEMS_VERSION,
            i64::try_from(count)?,
            generation
        ],
    )?;
    tx.execute(
        "DELETE FROM subagent_messages WHERE session_id=? AND position=?",
        params![id, position],
    )?;
    cleanup_merged_results(tx, id, position, 0, count)?;
    Ok(count)
}

/// The subagent's stored transcript, when it is kept one entry per row.
fn transcript_state(tx: &Connection, id: &str, position: i64) -> Result<Option<(i64, i64)>> {
    Ok(tx
        .query_row(
            "SELECT version, entries FROM subagent_transcript_state
             WHERE session_id=? AND position=?",
            params![id, position],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// Reads a subagent's transcript entries in order, with their media.
fn load_transcript_in_tx(
    db: &Connection,
    id: &str,
    position: i64,
    expected: usize,
) -> Result<Vec<serde_json::Value>> {
    let mut stmt = db.prepare(
        "SELECT entry_position, body FROM subagent_transcript_items
         WHERE session_id=? AND subagent_position=? ORDER BY entry_position",
    )?;
    let rows = stmt.query_map(params![id, position], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut entries = Vec::with_capacity(expected);
    for row in rows {
        let (entry_position, body) = row?;
        ensure!(
            entry_position == i64::try_from(entries.len())?,
            "incomplete subagent transcript"
        );
        entries.push(media::restore_transcript_item(
            db,
            id,
            position,
            entry_position,
            serde_json::from_str(&body)?,
        )?);
    }
    ensure!(entries.len() == expected, "incomplete subagent transcript");
    Ok(entries)
}

/// Writes the entries a save carries and drops the ones the transcript no
/// longer has, in the caller's transaction. A save that does not carry the
/// whole transcript needs stored entries to change; a legacy record is moved
/// to one row per entry first, so its unchanged entries survive.
fn write_transcript(
    tx: &Connection,
    id: &str,
    position: i64,
    write: &PreparedTranscript,
) -> Result<()> {
    let state = transcript_state(tx, id, position)?;
    if let Some((version, _)) = state {
        ensure!(
            version == SUBAGENT_TRANSCRIPT_VERSION,
            "unsupported subagent transcript storage version {version}"
        );
    } else if !write.full {
        let legacy: Option<String> = tx
            .query_row(
                "SELECT body FROM subagents WHERE session_id=? AND position=?",
                params![id, position],
                |row| row.get(0),
            )
            .optional()?;
        match legacy {
            Some(body) => {
                migrate_legacy_transcript(tx, id, position, &body)?;
            }
            None => bail!("incremental subagent transcript save has no stored transcript"),
        }
    }
    let len = i64::try_from(write.len)?;
    tx.execute(
        "DELETE FROM subagent_transcript_items
         WHERE session_id=? AND subagent_position=? AND entry_position>=?",
        params![id, position, len],
    )?;
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO subagent_transcript_items(session_id,subagent_position,entry_position,body)
             VALUES (?,?,?,?)
             ON CONFLICT(session_id,subagent_position,entry_position)
             DO UPDATE SET body=excluded.body WHERE body<>excluded.body",
        )?;
        for (entry_position, item) in &write.entries {
            if insert.execute(params![id, position, entry_position, item.body])? != 0 {
                item.link_transcript_item(tx, id, position, *entry_position)?;
            }
        }
    }
    // Every entry below the new length must be present: a save that carries
    // only the changed entries cannot fill a gap it does not know about.
    let stored: i64 = tx.query_row(
        "SELECT COUNT(*) FROM subagent_transcript_items
         WHERE session_id=? AND subagent_position=? AND entry_position<?",
        params![id, position, len],
        |row| row.get(0),
    )?;
    ensure!(
        stored as usize == write.len,
        "incremental subagent transcript has holes"
    );
    tx.execute(
        "INSERT INTO subagent_transcript_state(session_id,position,version,entries,generation)
         VALUES (?,?,?,?,?)
         ON CONFLICT(session_id,position) DO UPDATE SET
            version=excluded.version, entries=excluded.entries,
            generation=excluded.generation",
        params![
            id,
            position,
            SUBAGENT_TRANSCRIPT_VERSION,
            len,
            write.generation
        ],
    )?;
    Ok(())
}

/// Moves the transcript a legacy record holds inline to one row per entry,
/// with its media. The rows are verified to reproduce it before the caller's
/// save replaces the record that held it.
fn migrate_legacy_transcript(
    tx: &Connection,
    id: &str,
    position: i64,
    body: &str,
) -> Result<usize> {
    let serde_json::Value::Object(mut record) = serde_json::from_str::<serde_json::Value>(body)?
    else {
        bail!("invalid subagent record")
    };
    let Some(serde_json::Value::Array(entries)) = record.remove("transcript") else {
        bail!("legacy subagent record has no transcript to migrate")
    };
    let count = entries.len();
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO subagent_transcript_items(session_id,subagent_position,entry_position,body)
             VALUES (?,?,?,?)",
        )?;
        for (index, entry) in entries.iter().enumerate() {
            let entry_position = i64::try_from(index)?;
            let item = Packed::new(entry.clone());
            insert.execute(params![id, position, entry_position, item.body])?;
            item.link_transcript_item(tx, id, position, entry_position)?;
        }
    }
    let stored = load_transcript_in_tx(tx, id, position, count)?;
    ensure!(
        stored.len() == count,
        "subagent transcript migration count mismatch"
    );
    for (index, (want, got)) in entries.iter().zip(stored.iter()).enumerate() {
        ensure!(
            want == got,
            "subagent transcript migration changed entry {index}"
        );
    }
    Ok(count)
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
            messages.push(session::parse_message(media::restore(
                &tx,
                &m.id,
                "message",
                i64::try_from(messages.len())?,
                serde_json::from_str(&row?)?,
            )?)?);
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
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sessions WHERE cwd=? AND substr(id,1,length(?))=? LIMIT 1",
                params![self.cwd, id, id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Ok(Vec::new());
        }
        let rows: Vec<(String, i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT session_id, position, body FROM subagents WHERE session_id IN
                 (SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=?)
                 ORDER BY position",
            )?;
            let rows = stmt.query_map(params![self.cwd, id, id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut subagents = Vec::with_capacity(rows.len());
        for (session, position, body) in rows {
            let mut record: serde_json::Value = serde_json::from_str(&body)?;
            // The transcript is stored beside the record; readers (the
            // subagent detail view, resume, the SDK) still get the one object
            // they always did. A legacy record keeps its own inline.
            if let Some((version, entries)) = transcript_state(&tx, &session, position)? {
                ensure!(
                    version == SUBAGENT_TRANSCRIPT_VERSION,
                    "unsupported subagent transcript storage version {version}"
                );
                record["transcript"] = serde_json::Value::Array(load_transcript_in_tx(
                    &tx,
                    &session,
                    position,
                    usize::try_from(entries)?,
                )?);
            }
            subagents.push(record);
        }
        Ok(subagents)
    }

    fn save_subagent(
        &self,
        id: &str,
        position: usize,
        subagent: &serde_json::Value,
        transcript: &TranscriptWrite,
        messages: Option<&[Message]>,
    ) -> Result<bool> {
        let position = i64::try_from(position)?;
        let record = subagent.to_string();
        let transcript = PreparedTranscript::new(transcript)?;
        let update = match messages {
            Some(items) => {
                let mut packed = Vec::with_capacity(items.len());
                let mut merged = Vec::new();
                for (offset, message) in items.iter().enumerate() {
                    let value = session::message_json(message);
                    merged.extend(merged_results(&value, offset)?);
                    packed.push(Packed::new(value));
                }
                let total = packed.len();
                Some(SubagentUpdate {
                    packed,
                    from: 0,
                    total,
                    generation: None,
                    merged,
                })
            }
            None => None,
        };
        self.submit_subagent(SubagentJob {
            id: id.to_owned(),
            position,
            record,
            transcript,
            update,
        })
    }

    fn supports_subagent_incremental(&self) -> bool {
        true
    }

    fn supports_subagent_transcript_items(&self) -> bool {
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn save_subagent_from(
        &self,
        id: &str,
        position: usize,
        subagent: &serde_json::Value,
        transcript: &TranscriptWrite,
        tail: &[Message],
        from: usize,
        total: usize,
        generation: u64,
    ) -> Result<bool> {
        ensure!(from <= total, "invalid subagent save range");
        ensure!(
            tail.len() == total - from,
            "subagent tail does not match its range"
        );
        let position = i64::try_from(position)?;
        let record = subagent.to_string();
        let transcript = PreparedTranscript::new(transcript)?;
        let mut packed = Vec::with_capacity(tail.len());
        let mut merged = Vec::new();
        for (offset, message) in tail.iter().enumerate() {
            let value = session::message_json(message);
            merged.extend(merged_results(&value, from + offset)?);
            packed.push(Packed::new(value));
        }
        let update = Some(SubagentUpdate {
            packed,
            from,
            total,
            generation: Some(i64::try_from(generation)?),
            merged,
        });
        self.submit_subagent(SubagentJob {
            id: id.to_owned(),
            position,
            record,
            transcript,
            update,
        })
    }

    fn load_subagent_messages(&self, id: &str, position: usize) -> Result<Vec<Message>> {
        let position = i64::try_from(position)?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        let session: Option<String> = tx
            .query_row(
                "SELECT id FROM sessions WHERE cwd=? AND id=?",
                params![self.cwd, id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session) = session else {
            return Ok(Vec::new());
        };
        let state: Option<(i64, i64)> = tx
            .query_row(
                "SELECT version, messages FROM subagent_message_state
                 WHERE session_id=? AND position=?",
                params![session, position],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((version, count)) = state {
            ensure!(
                version == SUBAGENT_ITEMS_VERSION,
                "unsupported subagent message storage version {version}"
            );
            let expected = usize::try_from(count)?;
            let mut messages = load_items_in_tx(&tx, &session, position, expected)?;
            runtime::apply_results(&tx, &session, position, &mut messages)?;
            return Ok(messages);
        }
        let body: Option<String> = tx
            .query_row(
                "SELECT body FROM subagent_messages WHERE session_id=? AND position=?",
                params![session, position],
                |row| row.get(0),
            )
            .optional()?;
        let Some(body) = body else {
            return Ok(Vec::new());
        };
        let values = media::restore(
            &tx,
            &session,
            "child",
            position,
            serde_json::from_str(&body)?,
        )?;
        let serde_json::Value::Array(values) = values else {
            bail!("invalid subagent messages")
        };
        let mut messages = values
            .into_iter()
            .map(session::parse_message)
            .collect::<Result<Vec<_>>>()?;
        runtime::apply_results(&tx, &session, position, &mut messages)?;
        Ok(messages)
    }

    fn export_legacy_subagent(&self, id: &str, position: usize) -> Result<()> {
        let position = i64::try_from(position)?;
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let session: Option<String> = tx
            .query_row(
                "SELECT id FROM sessions WHERE cwd=? AND id=?",
                params![self.cwd, id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(session) = session else {
            bail!("no saved session `{id}`")
        };
        let state: Option<(i64, i64)> = tx
            .query_row(
                "SELECT version, messages FROM subagent_message_state
                 WHERE session_id=? AND position=?",
                params![session, position],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((version, count)) = state {
            ensure!(
                version == SUBAGENT_ITEMS_VERSION,
                "unsupported subagent message storage version {version}"
            );
            let expected = usize::try_from(count)?;
            let mut messages = load_items_in_tx(&tx, &session, position, expected)?;
            runtime::apply_results(&tx, &session, position, &mut messages)?;
            let values: Vec<serde_json::Value> =
                messages.iter().map(session::message_json).collect();
            let packed = Packed::new(serde_json::Value::Array(values));
            tx.execute(
                "INSERT OR REPLACE INTO subagent_messages(session_id,position,body) VALUES (?,?,?)",
                params![session, position, packed.body],
            )?;
            packed.link(&tx, &session, "child", position)?;
            cleanup_merged_results(&tx, &session, position, 0, messages.len())?;
            tx.execute(
                "DELETE FROM subagent_message_state WHERE session_id=? AND position=?",
                params![session, position],
            )?;
            tx.execute(
                "DELETE FROM subagent_message_items WHERE session_id=? AND subagent_position=?",
                params![session, position],
            )?;
        }
        // A client that does not know the per-entry table reads the transcript
        // from the subagent's record, so put it back there before dropping the
        // rows. Its media becomes inline again, as it was before the split.
        if let Some((version, entries)) = transcript_state(&tx, &session, position)? {
            ensure!(
                version == SUBAGENT_TRANSCRIPT_VERSION,
                "unsupported subagent transcript storage version {version}"
            );
            let entries =
                load_transcript_in_tx(&tx, &session, position, usize::try_from(entries)?)?;
            let body: Option<String> = tx
                .query_row(
                    "SELECT body FROM subagents WHERE session_id=? AND position=?",
                    params![session, position],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(body) = body {
                let mut record: serde_json::Value = serde_json::from_str(&body)?;
                record["transcript"] = serde_json::Value::Array(entries);
                tx.execute(
                    "UPDATE subagents SET body=? WHERE session_id=? AND position=?",
                    params![record.to_string(), session, position],
                )?;
            }
            tx.execute(
                "DELETE FROM subagent_transcript_state WHERE session_id=? AND position=?",
                params![session, position],
            )?;
            tx.execute(
                "DELETE FROM subagent_transcript_items WHERE session_id=? AND subagent_position=?",
                params![session, position],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn clear_subagents(&self, id: &str) -> Result<()> {
        ensure!(id != "", "no session id given");
        let db = self.db.lock().unwrap();
        db.execute(
            "DELETE FROM pending_tool_results WHERE scope>=0 AND session_id IN
            (SELECT id FROM sessions WHERE cwd=? AND substr(id,1,length(?))=?)",
            params![self.cwd, id, id],
        )?;
        for table in [
            "subagents",
            "subagent_messages",
            "subagent_message_items",
            "subagent_message_state",
            "subagent_message_media",
            "subagent_transcript_items",
            "subagent_transcript_state",
            "subagent_transcript_media",
        ] {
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
            "SELECT body,session_id,position FROM trajectory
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
                visit(media::restore(
                    &db,
                    row.get_ref(1)?.as_str()?,
                    "event",
                    row.get(2)?,
                    event,
                )?);
            }
        }
        Ok(())
    }

    /// Appends events at the session's next positions. Appending keeps the
    /// write small while a turn runs; an empty slice is a no-op.
    fn append_trajectory(&self, id: &str, events: &[serde_json::Value]) -> Result<()> {
        ensure!(id != "", "no session id given");
        let packed: Vec<Packed> = events
            .iter()
            .map(|event| Packed::new(event.clone()))
            .collect();
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
            for item in &packed {
                insert.execute(params![session, next, item.body])?;
                item.link(&tx, &session, "event", next)?;
                next += 1;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn save_trajectory(&self, id: &str, events: &[serde_json::Value]) -> Result<()> {
        ensure!(id != "", "no session id given");
        let packed: Vec<Packed> = events
            .iter()
            .map(|event| Packed::new(event.clone()))
            .collect();
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
            for (position, item) in packed.iter().enumerate() {
                let pos = i64::try_from(position)?;
                insert.execute(params![session, pos, item.body])?;
                item.link(&tx, &session, "event", pos)?;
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
    fn stale_snapshot_retries_with_fresh_data() -> Result<()> {
        let (_dir, path) = temp_db();
        let mut db = Connection::open(&path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE counter(n); INSERT INTO counter VALUES(0)",
        )?;
        let other = Connection::open(&path)?;
        let mut attempts = 0;
        retry_busy(|| {
            attempts += 1;
            // Force a stale snapshot on the first attempt.
            let tx = db.transaction()?;
            let n: i64 = tx.query_row("SELECT n FROM counter", [], |row| row.get(0))?;
            if attempts == 1 {
                other.execute("UPDATE counter SET n=1", [])?;
            }
            tx.execute("UPDATE counter SET n=?", [n + 1])?;
            tx.commit()?;
            Ok(())
        })?;
        assert_eq!(attempts, 2);
        assert_eq!(
            db.query_row("SELECT n FROM counter", [], |r| r.get::<_, i64>(0))?,
            2
        );
        Ok(())
    }

    #[test]
    fn writes_wait_for_another_connection_before_reading() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "abc");

        let contend = |write: &dyn Fn() -> Result<()>| -> Result<()> {
            let other = Connection::open(&path)?;
            other.execute_batch("BEGIN IMMEDIATE; UPDATE sessions SET updated=updated+1")?;
            let release = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                other.execute_batch("COMMIT")
            });
            let result = write();
            release.join().unwrap()?;
            result
        };

        let record = json!({"id": "explore-2"});
        let messages = [Message::user(vec![json!({"type":"text","text":"hi"})])];
        let m = meta("abc", "/w");
        contend(&|| store.save(&m, &messages))?;
        contend(&|| store.save_from(&m, &messages, 1, 2))?;
        assert_eq!(store.load("abc")?.1.len(), 2);
        contend(&|| {
            assert!(store.save_subagent(
                "abc",
                1,
                &record,
                &saved_transcript(),
                Some(&messages)
            )?);
            Ok(())
        })?;
        // A subagent read back keeps the shape it always had: the record plus
        // its transcript, stored here in its own table.
        let mut expected = record.clone();
        expected["transcript"] = json!([]);
        assert_eq!(store.load_subagents("abc")?, [expected]);
        assert_eq!(store.load_subagent_messages("abc", 1)?.len(), 1);
        contend(&|| store.save_trajectory("abc", &events()[..1]))?;
        contend(&|| store.append_trajectory("abc", &events()[1..]))?;
        assert_eq!(store.load_trajectory("abc")?, events());
        Ok(())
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
    fn media_shared_by_messages_nested_events_and_children_round_trips() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"YWJj"}});
        let result = json!({"type":"tool_result","tool_use_id":"t","content":[{"type":"text","text":"warning"},image]});
        let msg = Message::user(vec![image.clone(), result]);
        let before = session::message_json(&msg).to_string();
        store.save(&meta("media", "/w"), std::slice::from_ref(&msg))?;
        let events = vec![
            json!({"type":"tool_result","name":"office","images":[image]}),
            json!({"type":"tool_result","name":"code","images":[image]}),
        ];
        store.save_trajectory("media", &events[..1])?;
        store.append_trajectory("media", &events[1..])?;
        store.save_subagent(
            "media",
            0,
            &json!({}),
            &saved_transcript(),
            Some(std::slice::from_ref(&msg)),
        )?;
        drop(store);
        let store = open(&path, "/w".into())?;
        let db = Connection::open(&path)?;
        let count = || {
            db.query_row("SELECT count(*) FROM session_media", [], |r| {
                r.get::<_, i64>(0)
            })
        };
        assert_eq!(count()?, 1);
        for table in ["trajectory", "messages", "subagent_message_items"] {
            let saved: String =
                db.query_row(&format!("SELECT body FROM {table} LIMIT 1"), [], |r| {
                    r.get(0)
                })?;
            assert!(!saved.contains("YWJj") && saved.contains("harness_media"));
        }
        let legacy_children: i64 =
            db.query_row("SELECT COUNT(*) FROM subagent_messages", [], |r| r.get(0))?;
        assert_eq!(legacy_children, 0);
        let state: i64 = db.query_row("SELECT COUNT(*) FROM subagent_message_state", [], |r| {
            r.get(0)
        })?;
        assert_eq!(state, 1);
        assert_eq!(store.load_trajectory("med")?, events);
        assert_eq!(
            session::message_json(&store.load("media")?.1[0]).to_string(),
            before
        );
        assert_eq!(
            session::message_json(&store.load_subagent_messages("media", 0)?[0]).to_string(),
            before
        );
        store.clear_trajectory("media")?;
        store.clear_subagents("media")?;
        assert_eq!(count()?, 1);
        save_session(&store, "media");
        assert_eq!(count()?, 0);
        db.execute(
            "UPDATE messages SET body=? WHERE session_id='media'",
            [&before],
        )?;
        assert_eq!(
            session::message_json(&store.load("media")?.1[0]).to_string(),
            before
        );
        Ok(())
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

    fn assistant_msg(content: Vec<Value>) -> Message {
        Message {
            role: "assistant",
            content,
            source: None,
            at: None,
        }
    }

    fn item_messages(store: &Store, id: &str, position: usize) -> Vec<Message> {
        store.load_subagent_messages(id, position).unwrap()
    }

    /// What a test that is not about transcripts saves: no entries, written
    /// whole as on a subagent's first save.
    fn saved_transcript() -> TranscriptWrite {
        TranscriptWrite::full(Vec::new(), 1)
    }

    fn json_messages(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .map(|message| session::message_json(message).to_string())
            .collect()
    }

    #[test]
    fn incremental_subagent_items_round_trip_media_and_rewrites() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "inc");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"aW1n"}});
        let result = json!({"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"one"},image]});
        let m0 = Message::user(vec![json!({"type":"text","text":"start"})]);
        let m1 = assistant_msg(vec![
            json!({"type":"tool_use","id":"t1","name":"read","input":{}}),
        ]);
        let m2 = Message::user(vec![result]);
        let record = json!({"id":"child-1","position":0});
        assert!(store.save_subagent_from(
            "inc",
            0,
            &record,
            &saved_transcript(),
            &[m0.clone(), m1.clone(), m2.clone()],
            0,
            3,
            1
        )?);
        let loaded = item_messages(&store, "inc", 0);
        assert_eq!(
            json_messages(&loaded),
            json_messages(&[m0.clone(), m1.clone(), m2.clone()])
        );
        {
            let db = Connection::open(&path)?;
            let legacy: i64 =
                db.query_row("SELECT COUNT(*) FROM subagent_messages", [], |r| r.get(0))?;
            assert_eq!(legacy, 0);
            let state: (i64, i64) = db.query_row(
                "SELECT version,messages FROM subagent_message_state WHERE session_id='inc' AND position=0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(state, (SUBAGENT_ITEMS_VERSION, 3));
            let links: i64 = db.query_row(
                "SELECT COUNT(*) FROM subagent_message_media WHERE session_id='inc'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(links, 1);
        }
        // Rewrite the tail: change message 2 (same media, new text), append
        // 3 and 4, where message 4 references the same image again.
        let image2 = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"aW1n"}});
        let result2 = json!({"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"one-changed"},image2]});
        let m2b = Message::user(vec![result2]);
        let m3 = assistant_msg(vec![
            json!({"type":"tool_use","id":"t2","name":"read","input":{}}),
        ]);
        let m4 = Message::user(vec![
            json!({"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text":"two"},image2]}),
        ]);
        assert!(store.save_subagent_from(
            "inc",
            0,
            &record,
            &saved_transcript(),
            &[m2b.clone(), m3.clone(), m4.clone()],
            2,
            5,
            1
        )?);
        let loaded = item_messages(&store, "inc", 0);
        assert_eq!(
            json_messages(&loaded),
            json_messages(&[m0.clone(), m1.clone(), m2b.clone(), m3.clone(), m4.clone()])
        );
        {
            let db = Connection::open(&path)?;
            let payloads: i64 = db.query_row(
                "SELECT COUNT(*) FROM session_media WHERE session_id='inc'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(payloads, 1, "the same media payload is stored once");
            let links: i64 = db.query_row(
                "SELECT COUNT(*) FROM subagent_message_media WHERE session_id='inc'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(links, 2, "two messages reference the shared image");
            assert_eq!(store.load_subagent_messages("inc", 0)?.len(), 5);
        }
        // A shorter full rewrite removes the old trailing rows and their
        // media links, and releases payloads nobody references.
        let m1b = assistant_msg(vec![json!({"type":"text","text":"rewritten"})]);
        assert!(store.save_subagent_from(
            "inc",
            0,
            &record,
            &saved_transcript(),
            &[m0.clone(), m1b.clone()],
            0,
            2,
            2
        )?);
        let loaded = item_messages(&store, "inc", 0);
        assert_eq!(json_messages(&loaded), json_messages(&[m0, m1b]));
        let db = Connection::open(&path)?;
        let count = |sql: &str| -> Result<i64> { Ok(db.query_row(sql, [], |r| r.get(0))?) };
        assert_eq!(count("SELECT COUNT(*) FROM subagent_message_items")?, 2);
        assert_eq!(count("SELECT COUNT(*) FROM subagent_message_media")?, 0);
        assert_eq!(count("SELECT COUNT(*) FROM session_media")?, 0);
        Ok(())
    }

    #[test]
    fn incremental_save_rejects_a_missing_prefix_without_partial_writes() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "gap");
        let msg = Message::user(vec![json!({"type":"text","text":"hi"})]);
        let record = json!({"id":"child"});
        assert!(store.save_subagent_from(
            "gap",
            0,
            &record,
            &saved_transcript(),
            std::slice::from_ref(&msg),
            0,
            1,
            1
        )?);
        let next = Message::user(vec![json!({"type":"text","text":"next"})]);
        let error = store
            .save_subagent_from(
                "gap",
                0,
                &record,
                &saved_transcript(),
                std::slice::from_ref(&next),
                2,
                3,
                2,
            )
            .unwrap_err();
        assert!(error.to_string().contains("needs 2 saved messages"));
        assert_eq!(store.load_subagent_messages("gap", 0)?.len(), 1);
        let db = Connection::open(&path)?;
        let count: i64 = db.query_row("SELECT COUNT(*) FROM subagent_message_items", [], |r| {
            r.get(0)
        })?;
        assert_eq!(count, 1);
        Ok(())
    }

    #[test]
    fn legacy_subagent_migrates_atomically_with_media_and_pending_results() -> Result<()> {
        let (dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "old");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"bGVnYWN5"}});
        let m0 = Message::user(vec![image]);
        let m1 = assistant_msg(vec![
            json!({"type":"tool_use","id":"t1","name":"read","input":{}}),
        ]);
        let placeholder = json!({"type":"tool_result","tool_use_id":"t1","content":harness_core::agent::MISSING_RESULT,"is_error":true});
        let m2 = Message::user(vec![placeholder]);
        {
            let db = Connection::open(&path)?;
            let values: Vec<_> = [m0.clone(), m1.clone(), m2.clone()]
                .iter()
                .map(session::message_json)
                .collect();
            let packed = Packed::new(serde_json::Value::Array(values));
            db.execute(
                "INSERT INTO subagent_messages VALUES ('old',0,?)",
                params![packed.body],
            )?;
            packed.link(&db, "old", "child", 0)?;
            db.execute(
                "INSERT INTO pending_tool_results(session_id,scope,position,call_id,body) VALUES ('old',0,2,'t1',?)",
                params![json!({"type":"tool_result","tool_use_id":"t1","content":"real result","is_error":false}).to_string()],
            )?;
            // Unrelated pending rows must survive the migration cleanup.
            db.execute(
                "INSERT INTO pending_tool_results(session_id,scope,position,call_id,body) VALUES ('old',0,2,'other',?)",
                params![json!({"type":"tool_result","tool_use_id":"other","content":"x"}).to_string()],
            )?;
            db.execute(
                "INSERT INTO pending_tool_results(session_id,scope,position,call_id,body) VALUES ('old',1,2,'t1',?)",
                params![json!({"type":"tool_result","tool_use_id":"t1","content":"other scope"}).to_string()],
            )?;
        }
        let extra = assistant_msg(vec![json!({"type":"text","text":"after migration"})]);
        assert!(store.save_subagent_from(
            "old",
            0,
            &json!({}),
            &saved_transcript(),
            &[extra.clone()],
            3,
            4,
            7
        )?);
        let loaded = item_messages(&store, "old", 0);
        assert_eq!(loaded.len(), 4);
        assert_eq!(json_messages(&loaded[..2]), json_messages(&[m0, m1]));
        assert_eq!(loaded[2].content[0]["content"], json!("real result"));
        assert_eq!(json_messages(&loaded[3..]), json_messages(&[extra]));
        {
            let db = Connection::open(&path)?;
            let legacy: i64 = db.query_row(
                "SELECT COUNT(*) FROM subagent_messages WHERE session_id='old'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(legacy, 0, "the migrated legacy row is removed");
            let state: (i64, i64) = db.query_row(
                "SELECT version,generation FROM subagent_message_state WHERE session_id='old' AND position=0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(state, (SUBAGENT_ITEMS_VERSION, 7));
            let old_links: i64 = db.query_row(
                "SELECT COUNT(*) FROM session_media_links WHERE session_id='old' AND kind='child'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(old_links, 0);
            let item_links: i64 = db.query_row(
                "SELECT COUNT(*) FROM subagent_message_media WHERE session_id='old' AND message_position=0",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(item_links, 1);
            let merged: i64 = db.query_row(
                "SELECT COUNT(*) FROM pending_tool_results WHERE session_id='old' AND scope=0 AND position=2 AND call_id='t1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                merged, 0,
                "the merged pending result is cleaned with all four keys"
            );
            let unrelated: i64 = db.query_row(
                "SELECT COUNT(*) FROM pending_tool_results WHERE session_id='old'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                unrelated, 2,
                "other call ids and other scopes are untouched"
            );
            let backup: Option<String> = db
                .query_row(
                    "SELECT value FROM storage_meta WHERE key='subagent_items_backup'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let backup = backup.expect("a consistent backup is recorded before migration");
            assert!(std::path::Path::new(&backup).is_file());
            assert!(
                std::path::Path::new(&backup)
                    .extension()
                    .is_some_and(|e| e == "bak")
            );
        }
        // A corrupt legacy snapshot fails the transaction and leaves the old
        // table valid for a later retry.
        save_session(&store, "bad");
        {
            let db = Connection::open(&path)?;
            db.execute(
                "INSERT INTO subagent_messages VALUES ('bad',0,'not json')",
                [],
            )?;
            db.execute(
                "INSERT INTO pending_tool_results(session_id,scope,position,call_id,body) VALUES ('bad',0,0,'t','{}')",
                [],
            )?;
        }
        assert!(
            store
                .save_subagent_from(
                    "bad",
                    0,
                    &json!({}),
                    &saved_transcript(),
                    &[Message::user(vec![json!({"type":"text","text":"x"})])],
                    0,
                    1,
                    1
                )
                .is_err()
        );
        {
            let db = Connection::open(&path)?;
            let legacy: String = db.query_row(
                "SELECT body FROM subagent_messages WHERE session_id='bad' AND position=0",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(legacy, "not json");
            let state: i64 = db.query_row(
                "SELECT COUNT(*) FROM subagent_message_state WHERE session_id='bad'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(state, 0);
            let items: i64 = db.query_row(
                "SELECT COUNT(*) FROM subagent_message_items WHERE session_id='bad'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(items, 0);
            let pending: i64 = db.query_row(
                "SELECT COUNT(*) FROM pending_tool_results WHERE session_id='bad'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(pending, 1);
        }
        let _ = dir;
        Ok(())
    }

    #[test]
    fn pending_results_are_cleaned_only_after_their_exact_message_is_merged() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "merge");
        save_session(&store, "other");
        let m0 = Message::user(vec![json!({"type":"text","text":"start"})]);
        let m1 = assistant_msg(vec![
            json!({"type":"tool_use","id":"t1","name":"read","input":{}}),
        ]);
        let placeholder = Message::user(vec![json!({
            "type":"tool_result","tool_use_id":"t1",
            "content":harness_core::agent::MISSING_RESULT,"is_error":true
        })]);
        let record = json!({"id":"child"});
        assert!(store.save_subagent_from(
            "merge",
            0,
            &record,
            &saved_transcript(),
            &[m0.clone(), m1.clone(), placeholder.clone()],
            0,
            3,
            1
        )?);
        {
            let db = Connection::open(&path)?;
            for (session, scope, pos, call) in [
                ("merge", 0, 2, "t1"),
                ("merge", 0, 2, "t2"),
                ("merge", 1, 2, "t1"),
                ("other", 0, 2, "t1"),
                ("merge", 0, 5, "t1"),
            ] {
                db.execute(
                    "INSERT INTO pending_tool_results(session_id,scope,position,call_id,body) VALUES (?,?,?,?,?)",
                    params![session, scope, pos, call, json!({"type":"tool_result","tool_use_id":call,"content":"real"}).to_string()],
                )?;
            }
        }
        // Saving the same placeholder again must not delete the pending result.
        assert!(store.save_subagent_from(
            "merge",
            0,
            &record,
            &saved_transcript(),
            std::slice::from_ref(&placeholder),
            2,
            3,
            1
        )?);
        {
            let db = Connection::open(&path)?;
            let count: i64 =
                db.query_row("SELECT COUNT(*) FROM pending_tool_results", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(count, 5);
        }
        let merged = Message::user(vec![json!({
            "type":"tool_result","tool_use_id":"t1","content":"real","is_error":false
        })]);
        assert!(store.save_subagent_from(
            "merge",
            0,
            &record,
            &saved_transcript(),
            &[merged.clone()],
            2,
            3,
            1
        )?);
        {
            let db = Connection::open(&path)?;
            let rows = |session: &str, scope: i64, pos: i64, call: &str| -> Result<i64> {
                Ok(db.query_row(
                    "SELECT COUNT(*) FROM pending_tool_results WHERE session_id=? AND scope=? AND position=? AND call_id=?",
                    params![session, scope, pos, call],
                    |r| r.get(0),
                )?)
            };
            assert_eq!(rows("merge", 0, 2, "t1")?, 0);
            assert_eq!(rows("merge", 0, 2, "t2")?, 1, "other call id survives");
            assert_eq!(rows("merge", 1, 2, "t1")?, 1, "other subagent survives");
            assert_eq!(rows("other", 0, 2, "t1")?, 1, "other session survives");
            assert_eq!(
                rows("merge", 0, 5, "t1")?,
                1,
                "other message position survives"
            );
        }
        assert_eq!(
            json_messages(&item_messages(&store, "merge", 0)),
            json_messages(&[m0, m1, merged])
        );
        Ok(())
    }

    #[test]
    fn export_legacy_subagent_downgrades_new_items_and_migrates_back() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "down");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"ZG93bg=="}});
        let m0 = Message::user(vec![image, json!({"type":"text","text":"hello"})]);
        let m1 = assistant_msg(vec![json!({"type":"text","text":"world"})]);
        let record = json!({"id":"child"});
        assert!(store.save_subagent_from(
            "down",
            0,
            &record,
            &saved_transcript(),
            &[m0.clone(), m1.clone()],
            0,
            2,
            3
        )?);
        store.export_legacy_subagent("down", 0)?;
        assert_eq!(
            json_messages(&item_messages(&store, "down", 0)),
            json_messages(&[m0.clone(), m1.clone()])
        );
        let db = Connection::open(&path)?;
        let legacy: i64 = db.query_row(
            "SELECT COUNT(*) FROM subagent_messages WHERE session_id='down'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(legacy, 1);
        let state: i64 = db.query_row(
            "SELECT COUNT(*) FROM subagent_message_state WHERE session_id='down'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(state, 0);
        let items: i64 = db.query_row(
            "SELECT COUNT(*) FROM subagent_message_items WHERE session_id='down'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(items, 0);
        let old_links: i64 = db.query_row(
            "SELECT COUNT(*) FROM session_media_links WHERE session_id='down' AND kind='child'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(old_links, 1);
        let payload: i64 = db.query_row(
            "SELECT COUNT(*) FROM session_media WHERE session_id='down'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(payload, 1);
        drop(db);
        // Bringing a downgraded subagent back migrates it again in place.
        let next = assistant_msg(vec![json!({"type":"text","text":"later"})]);
        assert!(store.save_subagent_from(
            "down",
            0,
            &record,
            &saved_transcript(),
            &[next.clone()],
            2,
            3,
            4
        )?);
        assert_eq!(
            json_messages(&item_messages(&store, "down", 0)),
            json_messages(&[m0, m1.clone(), next])
        );
        Ok(())
    }

    #[test]
    fn clear_subagents_clears_incremental_tables_and_media() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "clear");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"Y2xlYXI="}});
        let msg = Message::user(vec![image.clone()]);
        save_subagent_from(&store, "clear", &msg)?;
        store.save_subagent(
            "clear",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::full(
                vec![json!({"type": "tool", "id": "t", "images": [image]})],
                1,
            ),
            None,
        )?;
        store.clear_subagents("clear")?;
        let db = Connection::open(&path)?;
        for table in [
            "subagent_message_items",
            "subagent_message_state",
            "subagent_message_media",
            "subagent_transcript_items",
            "subagent_transcript_state",
            "subagent_transcript_media",
        ] {
            let count: i64 =
                db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
            assert_eq!(count, 0, "{table}");
        }
        let media: i64 = db.query_row("SELECT COUNT(*) FROM session_media", [], |r| r.get(0))?;
        assert_eq!(media, 0);
        // Removing the whole session cascades through items and their media
        // links as well.
        save_session(&store, "gone");
        save_subagent_from(
            &store,
            "gone",
            &Message::user(vec![
                json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"Z29uZQ=="}}),
            ]),
        )?;
        store.save_subagent(
            "gone",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::full(
                vec![json!({"type": "tool", "id": "t", "images": [image]})],
                1,
            ),
            None,
        )?;
        store.remove("gone")?;
        let media: i64 = db.query_row("SELECT COUNT(*) FROM session_media", [], |r| r.get(0))?;
        assert_eq!(media, 0);
        let items: i64 = db.query_row(
            "SELECT COUNT(*) FROM subagent_message_items WHERE session_id='gone'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(items, 0);
        let links: i64 = db.query_row(
            "SELECT COUNT(*) FROM subagent_message_media WHERE session_id='gone'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(links, 0);
        for table in ["subagent_transcript_items", "subagent_transcript_media"] {
            let count: i64 = db.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE session_id='gone'"),
                [],
                |r| r.get(0),
            )?;
            assert_eq!(count, 0, "{table}");
        }
        Ok(())
    }

    #[test]
    fn legacy_inline_media_is_extracted_when_a_subagent_migrates() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "inline");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"aW5saW5l"}});
        let m0 = Message::user(vec![image, json!({"type":"text","text":"old inline row"})]);
        let m1 = assistant_msg(vec![json!({"type":"text","text":"ok"})]);
        {
            let db = Connection::open(&path)?;
            // A pre-media-table row: base64 inline, no session_media links.
            let body = serde_json::Value::Array(vec![
                session::message_json(&m0),
                session::message_json(&m1),
            ])
            .to_string();
            db.execute(
                "INSERT INTO subagent_messages VALUES ('inline',0,?)",
                params![body],
            )?;
        }
        let appended = Message::user(vec![json!({"type":"text","text":"new"})]);
        assert!(store.save_subagent_from(
            "inline",
            0,
            &json!({"id":"child"}),
            &saved_transcript(),
            std::slice::from_ref(&appended),
            2,
            3,
            1
        )?);
        let loaded = item_messages(&store, "inline", 0);
        assert_eq!(json_messages(&loaded), json_messages(&[m0, m1, appended]));
        let db = Connection::open(&path)?;
        let payloads: i64 = db.query_row(
            "SELECT COUNT(*) FROM session_media WHERE session_id='inline'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(payloads, 1);
        let links: i64 = db.query_row("SELECT COUNT(*) FROM subagent_message_media WHERE session_id='inline' AND message_position=0", [], |r| r.get(0))?;
        assert_eq!(links, 1);
        Ok(())
    }

    #[test]
    fn transcript_entries_are_stored_apart_from_the_subagent_record() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "split");
        let record = json!({"id": "child", "status": "running", "position": 0});
        let entries = vec![
            json!({"type": "user", "text": "go"}),
            json!({"type": "tool", "id": "t1", "name": "bash", "input": {}}),
            json!({"type": "text", "text": "done"}),
        ];
        assert!(store.save_subagent(
            "split",
            0,
            &record,
            &TranscriptWrite::full(entries.clone(), 1),
            None
        )?);
        {
            let db = Connection::open(&path)?;
            let body: String = db.query_row(
                "SELECT body FROM subagents WHERE session_id='split' AND position=0",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                body,
                record.to_string(),
                "the record holds no transcript of its own"
            );
            let state: (i64, i64) = db.query_row(
                "SELECT version, entries FROM subagent_transcript_state
                 WHERE session_id='split' AND position=0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(state, (SUBAGENT_TRANSCRIPT_VERSION, 3));
            // Count the rows each later save writes.
            db.execute_batch(
                "CREATE TABLE transcript_writes(n INTEGER);
                 CREATE TRIGGER transcript_insert AFTER INSERT ON subagent_transcript_items
                 BEGIN INSERT INTO transcript_writes VALUES (1); END;
                 CREATE TRIGGER transcript_update AFTER UPDATE ON subagent_transcript_items
                 BEGIN INSERT INTO transcript_writes VALUES (1); END;",
            )?;
        }
        // A result fills in entry 1 and a note appends entry 3: only those two
        // rows are written, not the two unchanged ones.
        let backfilled = json!({
            "type": "tool", "id": "t1", "name": "bash", "input": {}, "output": "ok"
        });
        let note = json!({"type": "note", "text": "saved"});
        assert!(store.save_subagent(
            "split",
            0,
            &json!({"id": "child", "status": "running", "position": 0, "tool_calls": 1}),
            &TranscriptWrite::delta(4, vec![(1, backfilled.clone()), (3, note.clone())], 1),
            None
        )?);
        {
            let db = Connection::open(&path)?;
            let writes: i64 =
                db.query_row("SELECT COUNT(*) FROM transcript_writes", [], |r| r.get(0))?;
            assert_eq!(writes, 2, "only the changed entries are written");
            let state: (i64, i64) = db.query_row(
                "SELECT version, entries FROM subagent_transcript_state
                 WHERE session_id='split' AND position=0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(state, (SUBAGENT_TRANSCRIPT_VERSION, 4));
        }
        let loaded = store.load_subagents("split")?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0]["status"], json!("running"));
        assert_eq!(loaded[0]["tool_calls"], json!(1));
        assert_eq!(
            loaded[0]["transcript"],
            json!([entries[0], backfilled, entries[2], note]),
            "the transcript is assembled for readers as it always was"
        );
        Ok(())
    }

    #[test]
    fn transcript_truncation_drops_entries_and_releases_their_media() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "cut");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"Y3V0"}});
        let entries = vec![
            json!({"type": "user", "text": "go"}),
            json!({"type": "tool", "id": "t1", "name": "read", "images": [image]}),
        ];
        assert!(store.save_subagent(
            "cut",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::full(entries.clone(), 1),
            None
        )?);
        {
            let db = Connection::open(&path)?;
            let count = |table: &str| -> Result<i64> {
                Ok(db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)
            };
            assert_eq!(count("subagent_transcript_media")?, 1);
            assert_eq!(count("session_media")?, 1);
            let body: String = db.query_row(
                "SELECT body FROM subagent_transcript_items
                 WHERE session_id='cut' AND entry_position=1",
                [],
                |r| r.get(0),
            )?;
            assert!(
                body.contains("harness_media"),
                "an entry's image is stored by digest, like other media"
            );
        }
        // A shorter transcript drops the tool entry and its image.
        assert!(store.save_subagent(
            "cut",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::delta(1, Vec::new(), 1),
            None
        )?);
        assert_eq!(
            store.load_subagents("cut")?[0]["transcript"],
            json!([entries[0]])
        );
        {
            let db = Connection::open(&path)?;
            let count = |sql: &str| -> Result<i64> { Ok(db.query_row(sql, [], |r| r.get(0))?) };
            assert_eq!(count("SELECT COUNT(*) FROM subagent_transcript_items")?, 1);
            assert_eq!(count("SELECT COUNT(*) FROM subagent_transcript_media")?, 0);
            assert_eq!(count("SELECT COUNT(*) FROM session_media")?, 0);
            let entries: i64 = db.query_row(
                "SELECT entries FROM subagent_transcript_state WHERE session_id='cut'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(entries, 1);
        }
        Ok(())
    }

    #[test]
    fn incremental_transcript_needs_stored_entries() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "fresh");
        let error = store
            .save_subagent(
                "fresh",
                0,
                &json!({"id": "child"}),
                &TranscriptWrite::delta(1, vec![(0, json!({"type": "note"}))], 1),
                None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("no stored transcript"));
        {
            let db = Connection::open(&path)?;
            for table in [
                "subagents",
                "subagent_transcript_state",
                "subagent_transcript_items",
            ] {
                let count: i64 =
                    db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
                assert_eq!(count, 0, "{table}");
            }
        }
        // A whole transcript needs nothing stored before it.
        let entries = vec![json!({"type": "user", "text": "go"})];
        assert!(store.save_subagent(
            "fresh",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::full(entries.clone(), 1),
            None
        )?);
        assert_eq!(
            store.load_subagents("fresh")?[0]["transcript"],
            json!(entries)
        );
        Ok(())
    }

    #[test]
    fn legacy_record_transcript_is_read_then_migrated_with_its_media() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "old");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"bGVnYWN5"}});
        let legacy = json!({
            "id": "child",
            "status": "stopped",
            "position": 0,
            "transcript": [
                {"type": "user", "text": "go"},
                {"type": "tool", "id": "t1", "images": [image]},
            ],
        });
        {
            let db = Connection::open(&path)?;
            db.execute(
                "INSERT INTO subagents VALUES ('old',0,?)",
                params![legacy.to_string()],
            )?;
        }
        // A legacy record reads exactly as it was saved.
        assert_eq!(store.load_subagents("old")?, [legacy.clone()]);
        // The first save that does not carry the whole transcript moves the
        // entries it leaves alone to their own rows.
        let appended = json!({"type": "note", "text": "continued"});
        assert!(store.save_subagent(
            "old",
            0,
            &json!({"id": "child", "status": "stopped", "position": 0}),
            &TranscriptWrite::delta(3, vec![(2, appended.clone())], 1),
            None
        )?);
        assert_eq!(
            store.load_subagents("old")?[0]["transcript"],
            json!([legacy["transcript"][0], legacy["transcript"][1], appended])
        );
        {
            let db = Connection::open(&path)?;
            let state: (i64, i64) = db.query_row(
                "SELECT version, entries FROM subagent_transcript_state
                 WHERE session_id='old' AND position=0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(state, (SUBAGENT_TRANSCRIPT_VERSION, 3));
            let body: String = db.query_row(
                "SELECT body FROM subagents WHERE session_id='old' AND position=0",
                [],
                |r| r.get(0),
            )?;
            assert!(!body.contains("transcript"), "the record is metadata only");
            let payloads: i64 = db.query_row(
                "SELECT COUNT(*) FROM session_media WHERE session_id='old'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(payloads, 1, "the image saved inline is now a payload");
            let links: i64 = db.query_row(
                "SELECT COUNT(*) FROM subagent_transcript_media
                 WHERE session_id='old' AND entry_position=1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(links, 1);
            let backup: Option<String> = db
                .query_row(
                    "SELECT value FROM storage_meta WHERE key='subagent_items_backup'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let backup = backup.expect("a consistent copy is kept before migrating");
            assert!(std::path::Path::new(&backup).is_file());
        }
        Ok(())
    }

    #[test]
    fn a_corrupt_legacy_transcript_leaves_the_record_for_a_later_retry() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "bad");
        {
            let db = Connection::open(&path)?;
            db.execute(
                "INSERT INTO subagents VALUES ('bad',0,?)",
                params![json!({"id": "child", "transcript": "not an array"}).to_string()],
            )?;
        }
        assert!(
            store
                .save_subagent(
                    "bad",
                    0,
                    &json!({"id": "child"}),
                    &TranscriptWrite::delta(1, vec![(0, json!({"type": "note"}))], 1),
                    None,
                )
                .is_err()
        );
        let db = Connection::open(&path)?;
        let body: String = db.query_row(
            "SELECT body FROM subagents WHERE session_id='bad' AND position=0",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body)?["transcript"],
            json!("not an array"),
            "the legacy record is untouched"
        );
        for table in ["subagent_transcript_state", "subagent_transcript_items"] {
            let count: i64 =
                db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
            assert_eq!(count, 0, "{table}");
        }
        Ok(())
    }

    #[test]
    fn export_legacy_subagent_puts_the_transcript_back_into_the_record() -> Result<()> {
        let (_dir, path) = temp_db();
        let store = open(&path, "/w".into())?;
        save_session(&store, "down");
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"ZG93bg=="}});
        let entries = vec![json!({"type": "tool", "id": "t", "images": [image]})];
        assert!(store.save_subagent(
            "down",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::full(entries.clone(), 1),
            None
        )?);
        store.export_legacy_subagent("down", 0)?;
        {
            let db = Connection::open(&path)?;
            let body: String = db.query_row(
                "SELECT body FROM subagents WHERE session_id='down' AND position=0",
                [],
                |r| r.get(0),
            )?;
            let record: serde_json::Value = serde_json::from_str(&body)?;
            assert_eq!(
                record["transcript"],
                json!(entries),
                "a client that reads the record gets the transcript inline"
            );
            for table in [
                "subagent_transcript_state",
                "subagent_transcript_items",
                "subagent_transcript_media",
                "session_media",
            ] {
                let count: i64 =
                    db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
                assert_eq!(count, 0, "{table}");
            }
        }
        assert_eq!(
            store.load_subagents("down")?[0]["transcript"],
            json!(entries)
        );
        // Saving it again migrates it back to one row per entry.
        let note = json!({"type": "note", "text": "back"});
        assert!(store.save_subagent(
            "down",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::delta(2, vec![(1, note.clone())], 2),
            None
        )?);
        assert_eq!(
            store.load_subagents("down")?[0]["transcript"],
            json!([entries[0], note])
        );
        Ok(())
    }

    /// An older database's release trigger only checked the tables it knew,
    /// so opening it must replace it: removing a message must not release a
    /// payload the transcript still links.
    #[test]
    fn old_release_triggers_learn_about_every_media_table() -> Result<()> {
        let (_dir, path) = temp_db();
        {
            let db = Connection::open(&path)?;
            db.execute_batch(
                "PRAGMA journal_mode=WAL;
                CREATE TABLE session_media (
                    session_id TEXT NOT NULL, digest TEXT NOT NULL, payload TEXT NOT NULL,
                    PRIMARY KEY(session_id,digest)
                ) WITHOUT ROWID;
                CREATE TABLE session_media_links (
                    session_id TEXT NOT NULL, kind TEXT NOT NULL, position INTEGER NOT NULL,
                    digest TEXT NOT NULL, PRIMARY KEY(session_id,kind,position,digest)
                ) WITHOUT ROWID;
                CREATE TRIGGER media_release AFTER DELETE ON session_media_links BEGIN
                    DELETE FROM session_media WHERE session_id=OLD.session_id AND digest=OLD.digest
                    AND NOT EXISTS (SELECT 1 FROM session_media_links WHERE session_id=OLD.session_id AND digest=OLD.digest);
                END;",
            )?;
        }
        let store = open(&path, "/w".into())?;
        {
            let db = Connection::open(&path)?;
            for name in [
                "media_release",
                "subagent_message_media_link_release",
                "subagent_transcript_media_link_release",
            ] {
                let sql: String = db.query_row(
                    "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?",
                    [name],
                    |r| r.get(0),
                )?;
                for table in MEDIA_LINK_TABLES {
                    assert!(sql.contains(table), "{name} does not check {table}");
                }
            }
        }
        // The same image is in a message and in a transcript entry. Dropping
        // the message must leave the entry's image readable.
        let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"c2hhcmVk"}});
        let with_image = [Message::user(vec![image.clone()])];
        store.save(&meta("triggers", "/w"), &with_image)?;
        let entries = vec![json!({"type": "tool", "id": "t", "images": [image.clone()]})];
        assert!(store.save_subagent(
            "triggers",
            0,
            &json!({"id": "child"}),
            &TranscriptWrite::full(entries.clone(), 1),
            None
        )?);
        // Replacing the message with one without the image releases only its
        // own link.
        let plain = [Message::user(vec![
            json!({"type": "text", "text": "no image"}),
        ])];
        store.save(&meta("triggers", "/w"), &plain)?;
        assert_eq!(
            store.load_subagents("triggers")?[0]["transcript"],
            json!(entries)
        );
        store.clear_subagents("triggers")?;
        let db = Connection::open(&path)?;
        let payloads: i64 = db.query_row("SELECT COUNT(*) FROM session_media", [], |r| r.get(0))?;
        assert_eq!(payloads, 0);
        Ok(())
    }

    fn save_subagent_from(store: &Store, id: &str, message: &Message) -> Result<()> {
        store.save_subagent_from(
            id,
            0,
            &json!({"id":"child"}),
            &saved_transcript(),
            std::slice::from_ref(message),
            0,
            1,
            1,
        )?;
        Ok(())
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
