//! Saved conversations, so a later run can pick one up again
//! (`--continue`, `--resume`, `/resume`).
//!
//! In the default file backend each conversation is a JSON Lines file in `~/.harness/sessions/`: a
//! header line (id, working directory, title, model, times), then one
//! message per line in the history's Anthropic form. The file is rewritten
//! after every turn, through a temporary file, so it is never left half
//! written; listing reads only the header lines. Conversations can hold
//! file contents and command output, so the files are readable by their
//! owner only.

pub mod checkpoint;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::llm::Message;

/// Bumped when the file layout changes incompatibly.
const VERSION: u64 = 1;

/// What a session file's header says about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub id: String,
    /// Managed separately from turn snapshots so autosaves cannot undo archiving.
    pub archived: bool,
    /// The working directory it ran in; sessions are listed per directory.
    pub cwd: String,
    /// The first prompt, cut to one short line.
    pub title: String,
    /// The `provider/model` in use when it was last saved.
    pub model: String,
    /// The system prompt the conversation was created with, kept so a
    /// restored session sends the same prompt-cache prefix. Older sessions
    /// leave it unset and rebuild it.
    pub system: Option<String>,
    /// The tools the conversation was created with, by name, so a restore
    /// keeps the same set where it is still available. Older sessions leave
    /// it unset and rebuild from the current extensions.
    pub tools: Option<Vec<String>>,
    /// The session's reasoning effort override, if one was chosen.
    pub effort: Option<String>,
    /// The browser exposed to this conversation: builtin or Chrome extension.
    pub browser_mode: Option<String>,
    /// The project this conversation belongs to, if any.
    pub project_id: Option<String>,
    /// A project coordinator: dispatches sessions instead of working itself.
    pub orchestrator: bool,
    pub parent_session_id: Option<String>,
    /// The last snapshot was taken before the turn reached a terminal state.
    pub interrupted: bool,
    /// Inbox rows incorporated into the next snapshot, never read from history.
    pub received: Vec<i64>,
    /// Unix seconds.
    pub created: u64,
    pub updated: u64,
    pub messages: usize,
    /// How long the conversation's last finished run took, in seconds.
    pub elapsed: u64,
    /// The git worktree checkout this conversation worked in, as saved by
    /// [`crate::subagent::worktree::Worktree::checkout`]. Older sessions have
    /// none. Reopening verifies it without recreating or merging.
    pub worktree: Option<Value>,
}

/// Where sessions are saved.
#[derive(Clone)]
pub struct Store(Arc<dyn Backend>);

/// What a save writes of a subagent's transcript. A backend that stores the
/// transcript beside the subagent's metadata (the file backend) is always
/// given every entry; the desktop store keeps one row per entry and takes the
/// entries that changed since the last commit.
#[derive(Debug, Clone)]
pub struct TranscriptWrite {
    /// The transcript's length now. A stored entry at or beyond it is gone.
    pub len: usize,
    /// Entries to store: every one when `full`, otherwise only those added or
    /// changed since the last committed save, ascending by position.
    pub entries: Vec<(usize, Value)>,
    /// Whether `entries` is the whole transcript.
    pub full: bool,
    /// Identifies a rewritten transcript, so a backend can tell an append from
    /// a rewrite of the same entries.
    pub generation: u64,
}

impl TranscriptWrite {
    /// The whole transcript: every entry, in order.
    pub fn full(entries: Vec<Value>, generation: u64) -> Self {
        Self {
            len: entries.len(),
            entries: entries.into_iter().enumerate().collect(),
            full: true,
            generation,
        }
    }

    /// Only the entries at `entries` changed; the transcript is `len` long.
    pub fn delta(len: usize, entries: Vec<(usize, Value)>, generation: u64) -> Self {
        Self {
            len,
            entries,
            full: false,
            generation,
        }
    }

    /// The entries in position order, or `None` when `entries` is only a part
    /// of the transcript and the backend cannot merge it.
    pub fn ordered(&self) -> Option<Vec<&Value>> {
        self.full
            .then(|| self.entries.iter().map(|(_, e)| e).collect())
    }
}

/// The runtime saves whole snapshots at turn and tool boundaries.
pub trait Backend: Send + Sync {
    fn runtime(&self) -> Option<Arc<crate::runtime::RecoveryManager>> {
        None
    }
    fn save(&self, meta: &Meta, messages: &[Message]) -> Result<()>;
    fn supports_incremental(&self) -> bool {
        false
    }
    fn save_from(
        &self,
        _meta: &Meta,
        _tail: &[Message],
        _from: usize,
        _total: usize,
    ) -> Result<()> {
        bail!("incremental save is not supported by this backend")
    }
    /// Desktop queues steering and managed-session reports until a snapshot
    /// containing them commits. File-only backends have no live task inbox.
    fn enqueue_input(&self, _id: &str, _content: &[Value]) -> Result<Option<i64>> {
        Ok(None)
    }
    fn withdraw_input(&self, _id: &str, _receipt: i64) -> Result<()> {
        Ok(())
    }
    fn pending_inputs(&self, _id: &str) -> Result<Vec<(i64, Vec<Value>)>> {
        Ok(Vec::new())
    }
    fn list(&self, cwd: &str) -> Result<Vec<Meta>>;
    /// The conversations saved in any working directory, most recently
    /// updated first. A backend that serves one directory leaves this empty.
    fn list_all(&self) -> Result<Vec<Meta>> {
        Ok(Vec::new())
    }
    fn load(&self, id: &str) -> Result<(Meta, Vec<Message>)>;
    fn set_archived(&self, cwd: &str, id: &str, archived: bool) -> Result<()>;
    fn remove(&self, id: &str) -> Result<()>;
    /// Rewinding to the start is valid even before the first save.
    fn clear(&self, id: &str) -> Result<()>;
    fn transcript(&self, _id: &str) -> Option<PathBuf> {
        None
    }
    /// The subagents saved with the session, in the order they started: how
    /// each is doing and its transcript, but not its conversation.
    fn load_subagents(&self, _id: &str) -> Result<Vec<Value>> {
        Ok(Vec::new())
    }
    /// Saves the subagent at `position`: its metadata `subagent` (which never
    /// carries a `transcript` field), that `transcript`, and with `messages`
    /// its conversation too (without them the one saved before stays). False
    /// if it was not saved, as the session itself is not yet.
    fn save_subagent(
        &self,
        _id: &str,
        _position: usize,
        _subagent: &Value,
        _transcript: &TranscriptWrite,
        _messages: Option<&[Message]>,
    ) -> Result<bool> {
        Ok(false)
    }
    /// Whether the backend persists subagent conversations incrementally by
    /// message instead of rewriting one snapshot array.
    fn supports_subagent_incremental(&self) -> bool {
        false
    }
    /// Whether the backend keeps the transcript entry by entry, apart from the
    /// subagent's metadata record, so a save writes only what changed. Others
    /// are given the whole transcript with every save.
    fn supports_subagent_transcript_items(&self) -> bool {
        false
    }
    /// Saves the conversation of subagent `position` from `from` through
    /// `total - 1` (`tail`), plus new position-specific media, in one
    /// transaction. `generation` identifies a rewritten history; backends
    /// that only support snapshots keep the default and use `save_subagent`.
    #[allow(clippy::too_many_arguments)]
    fn save_subagent_from(
        &self,
        _id: &str,
        _position: usize,
        _subagent: &Value,
        _transcript: &TranscriptWrite,
        _tail: &[Message],
        _from: usize,
        _total: usize,
        _generation: u64,
    ) -> Result<bool> {
        bail!("incremental subagent save is not supported by this backend")
    }
    /// Re-exports one subagent's conversation into the legacy snapshot table,
    /// for falling back to a client that does not know the newer tables.
    fn export_legacy_subagent(&self, _id: &str, _position: usize) -> Result<()> {
        Ok(())
    }
    /// The saved conversation of the subagent at `position`; empty if there
    /// is none.
    fn load_subagent_messages(&self, _id: &str, _position: usize) -> Result<Vec<Message>> {
        Ok(Vec::new())
    }
    fn clear_subagents(&self, _id: &str) -> Result<()> {
        Ok(())
    }
    /// The session's saved trajectory events, oldest first. Each is an opaque
    /// JSON event as the runtime observed it; backends without a trajectory
    /// store return none. Missing files read as empty.
    fn load_trajectory(&self, id: &str) -> Result<Vec<Value>> {
        let mut events = Vec::new();
        self.visit_trajectory(id, &mut |event| events.push(event))?;
        Ok(events)
    }
    /// Visit all rows in order. Transcript replay can fold streaming deltas
    /// as they are read without holding a JSON tree for every token.
    fn visit_trajectory(&self, _id: &str, _visit: &mut dyn FnMut(Value)) -> Result<()> {
        Ok(())
    }
    /// Replaces the session's saved trajectory events with `events`, in order.
    /// An empty list clears them. Event bodies are stored without the backend
    /// interpreting their fields, so new event kinds need no schema change.
    fn save_trajectory(&self, _id: &str, _events: &[Value]) -> Result<()> {
        Ok(())
    }
    /// Adds events after the ones already saved. Backends that persist
    /// trajectories override this; the default saves nothing, so backend
    /// adapters that only implement `save` never fail on trajectory writes.
    fn append_trajectory(&self, _id: &str, _events: &[Value]) -> Result<()> {
        Ok(())
    }
    fn clear_trajectory(&self, _id: &str) -> Result<()> {
        Ok(())
    }
}

impl std::ops::Deref for Store {
    type Target = dyn Backend;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

struct Files {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_backend(Files { dir: dir.into() })
    }

    pub fn with_backend(backend: impl Backend + 'static) -> Self {
        Self(Arc::new(backend))
    }

    /// `~/.harness/sessions`, or nothing without a home directory.
    pub fn default_location() -> Option<Self> {
        crate::util::harness_home().map(|dir| Self::new(dir.join("sessions")))
    }
}

impl Files {
    /// Finds a session by its id or a unique prefix of it.
    pub fn find(&self, id: &str) -> Result<PathBuf> {
        let exact = self.path(id);
        if exact.is_file() {
            return Ok(exact);
        }
        let entries = std::fs::read_dir(&self.dir)
            .map(|e| e.flatten().collect::<Vec<_>>())
            .unwrap_or_default();
        let mut matches: Vec<PathBuf> = entries
            .into_iter()
            .map(|e| e.path())
            .filter(|p| is_session_file(p))
            .filter(|p| {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.starts_with(id))
            })
            .collect();
        match matches.len() {
            _ if id.is_empty() => bail!("no session id given"),
            0 => bail!("no saved session `{id}`"),
            1 => Ok(matches.remove(0)),
            n => bail!("`{id}` matches {n} sessions; give more of the id"),
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    fn subagents_dir(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.subagents"))
    }
}

impl Backend for Files {
    fn transcript(&self, id: &str) -> Option<PathBuf> {
        Some(self.path(id))
    }

    fn load_subagents(&self, id: &str) -> Result<Vec<Value>> {
        let dir = self.subagents_dir(id);
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let position = path.file_name().and_then(|n| n.to_str());
            let position = position.and_then(|n| n.strip_suffix(".json")?.parse::<usize>().ok());
            if let Some(position) = position {
                let subagent = serde_json::from_str(&std::fs::read_to_string(&path)?);
                found.push((position, subagent.context("bad subagent save")?));
            }
        }
        found.sort_by_key(|(position, _)| *position);
        Ok(found.into_iter().map(|(_, subagent)| subagent).collect())
    }

    fn save_subagent(
        &self,
        id: &str,
        position: usize,
        subagent: &Value,
        transcript: &TranscriptWrite,
        messages: Option<&[Message]>,
    ) -> Result<bool> {
        if !self.path(id).is_file() {
            return Ok(false);
        }
        let dir = self.subagents_dir(id);
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        if let Some(messages) = messages {
            let messages: Vec<Value> = messages.iter().map(message_json).collect();
            write_private(&dir.join(format!("{position}.messages")), &json!(messages))?;
        }
        // A file holds the whole subagent, so its transcript stays in the
        // record; this backend only takes full transcript writes.
        let entries = transcript
            .ordered()
            .context("a file-backed subagent needs its whole transcript")?;
        let mut record = subagent.clone();
        record["transcript"] = Value::Array(entries.into_iter().cloned().collect());
        write_private(&dir.join(format!("{position}.json")), &record)?;
        Ok(true)
    }

    fn load_subagent_messages(&self, id: &str, position: usize) -> Result<Vec<Message>> {
        let path = self.subagents_dir(id).join(format!("{position}.messages"));
        match std::fs::read_to_string(&path) {
            Ok(text) => parse_messages(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn clear_subagents(&self, id: &str) -> Result<()> {
        match std::fs::remove_dir_all(self.subagents_dir(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).context("clearing saved subagents")
            }
            _ => Ok(()),
        }
    }

    fn visit_trajectory(&self, id: &str, visit: &mut dyn FnMut(Value)) -> Result<()> {
        ensure!(!id.is_empty(), "no session id given");
        // Accept an id or a unique prefix of a saved session, or of a
        // trajectory whose session file has not been written yet.
        let sidecar = if let Ok(path) = self.find(id) {
            trajectory_path(&path)
        } else {
            let mut matches: Vec<PathBuf> = std::fs::read_dir(&self.dir)
                .map(|e| e.flatten().collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
                        s.strip_suffix(".trajectory.jsonl")
                            .is_some_and(|stem| stem.starts_with(id))
                    })
                })
                .collect();
            if matches.len() != 1 {
                return Ok(());
            }
            matches.remove(0)
        };
        if !sidecar.is_file() {
            return Ok(());
        }
        let file = match std::fs::File::open(&sidecar) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", sidecar.display())),
        };
        // A torn final line or a malformed event must not hide later rows.
        for line in BufReader::new(file).split(b'\n') {
            if let Ok(event) = serde_json::from_slice(&line?) {
                visit(event);
            }
        }
        Ok(())
    }

    fn save_trajectory(&self, id: &str, events: &[Value]) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        ensure!(!id.is_empty(), "no session id given");
        if events.is_empty() {
            return self.clear_trajectory(id);
        }
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let sidecar = trajectory_path(&self.path(id));
        // Per process, so two writers never share a temporary file.
        let tmp = self
            .dir
            .join(format!("{id}.trajectory.jsonl.{}.tmp", std::process::id()));
        let mut out = String::new();
        for event in events {
            out.push_str(&event.to_string());
            out.push('\n');
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(out.as_bytes())
            .and_then(|()| file.sync_all())?;
        std::fs::rename(&tmp, &sidecar)
            .with_context(|| format!("writing {}", sidecar.display()))?;
        Ok(())
    }

    fn append_trajectory(&self, id: &str, events: &[Value]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut all = self.load_trajectory(id)?;
        all.extend_from_slice(events);
        self.save_trajectory(id, &all)
    }

    fn clear_trajectory(&self, id: &str) -> Result<()> {
        remove_trajectory_file(&trajectory_path(&self.path(id)))
    }

    fn clear(&self, id: &str) -> Result<()> {
        match std::fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).context("removing the saved conversation")
            }
            _ => {
                let _ = remove_trajectory_file(&trajectory_path(&self.path(id)));
                remove_archive_marker(&self.path(id))
            }
        }
    }

    /// Writes the conversation, replacing any earlier save of it.
    fn save(&self, meta: &Meta, messages: &[Message]) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let path = self.path(&meta.id);
        // Per process, so two runs saving the same session never share one.
        let tmp = self
            .dir
            .join(format!("{}.jsonl.{}.tmp", meta.id, std::process::id()));
        let header = json!({
            "version": VERSION,
            "id": meta.id,
            "cwd": meta.cwd,
            "title": meta.title,
            "model": meta.model,
            "system": meta.system,
            "tools": meta.tools,
            "effort": meta.effort,
            "browser_mode": meta.browser_mode,
            "project_id": meta.project_id,
            "orchestrator": meta.orchestrator,
            "parent_session_id": meta.parent_session_id,
            "interrupted": meta.interrupted,
            "created": meta.created,
            "updated": meta.updated,
            "messages": messages.len(),
            "elapsed": meta.elapsed,
            "worktree": meta.worktree,
        });
        let mut out = String::new();
        for line in std::iter::once(header).chain(messages.iter().map(message_json)) {
            out.push_str(&line.to_string());
            out.push('\n');
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(out.as_bytes())
            .and_then(|()| file.sync_all())?;
        std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// Sessions saved from `cwd`, most recently updated first. Unreadable
    /// files are skipped.
    fn list(&self, cwd: &str) -> Result<Vec<Meta>> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Ok(Vec::new());
        };
        let mut found: Vec<Meta> = entries
            .flatten()
            .filter(|e| is_session_file(&e.path()))
            .filter_map(|e| read_header(&e.path()).ok())
            .filter(|m| m.cwd == cwd)
            .collect();
        found.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| b.id.cmp(&a.id)));
        Ok(found)
    }

    /// Deletes a saved session's file and its sidecars.
    fn remove(&self, id: &str) -> Result<()> {
        let path = self.find(id)?;
        // `id` may be a prefix of the session's.
        let _ = std::fs::remove_dir_all(path.with_extension("subagents"));
        let _ = remove_trajectory_file(&trajectory_path(&path));
        std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        remove_archive_marker(&path)
    }

    fn set_archived(&self, cwd: &str, id: &str, archived: bool) -> Result<()> {
        if Path::new(id).file_name() != Some(id.as_ref()) {
            bail!("invalid session id");
        }
        let path = self.path(id);
        let meta = read_header(&path)?;
        if meta.cwd != cwd || meta.id != id {
            bail!("no saved session");
        }
        if archived {
            match std::fs::File::create_new(path.with_extension("jsonl.archived")) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e.into()),
                _ => Ok(()),
            }
        } else {
            remove_archive_marker(&path)
        }
    }

    /// Reads a session back: its header and its history.
    fn load(&self, id: &str) -> Result<(Meta, Vec<Message>)> {
        let path = self.find(id)?;
        let file =
            std::fs::File::open(&path).with_context(|| format!("reading {}", path.display()))?;
        let mut lines = BufReader::new(file).lines();
        let header = lines.next().context("empty session file")??;
        let meta = file_meta(&header, &path)?;
        let mut messages = Vec::new();
        for (i, line) in lines.enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(&line)
                .with_context(|| format!("{}: message {}", path.display(), i + 1))?;
            messages.push(
                parse_message(value)
                    .with_context(|| format!("{}: message {}", path.display(), i + 1))?,
            );
        }
        Ok((meta, messages))
    }
}

fn remove_archive_marker(path: &Path) -> Result<()> {
    match std::fs::remove_file(path.with_extension("jsonl.archived")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The trajectory sidecar beside `<id>.jsonl`.
fn trajectory_path(path: &Path) -> PathBuf {
    path.with_extension("trajectory.jsonl")
}

/// A conversation file, not one of the JSONL sidecars in the same directory.
fn is_session_file(path: &Path) -> bool {
    path.extension().is_some_and(|x| x == "jsonl")
        && !path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.ends_with(".trajectory"))
}

/// Replaces the file at `path` with `value`, readable only by the user.
fn write_private(path: &Path, value: &Value) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    file.write_all(value.to_string().as_bytes())
        .and_then(|()| file.sync_all())?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

/// A saved conversation, as an array of messages.
pub fn parse_messages(text: &str) -> Result<Vec<Message>> {
    let messages: Vec<Value> = serde_json::from_str(text).context("bad saved conversation")?;
    messages.into_iter().map(parse_message).collect()
}

fn remove_trajectory_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).context("clearing saved trajectory")
        }
        _ => Ok(()),
    }
}

/// Saves the conversation in progress after each turn, and through its
/// [`Autosave`] after each round of tool calls within one: a new one, or one
/// that was resumed and continues under its id.
pub struct Recorder {
    saver: Autosave,
}

/// A handle on a [`Recorder`] that the agent saves its conversation through
/// while a turn runs, so that a crash loses at most the round under way. It
/// follows the recorder: after a `/clear` or `/resume` it saves the new
/// conversation.
#[derive(Clone)]
pub struct Autosave {
    store: Store,
    meta: Arc<Mutex<Meta>>,
}

impl Autosave {
    /// Where the conversation is saved.
    pub fn store(&self) -> Store {
        self.store.clone()
    }

    pub fn supports_incremental(&self) -> bool {
        self.store.supports_incremental()
    }

    pub fn supports_subagent_incremental(&self) -> bool {
        self.store.supports_subagent_incremental()
    }

    pub fn supports_subagent_transcript_items(&self) -> bool {
        self.store.supports_subagent_transcript_items()
    }

    /// The header the next save will write, including a resumed or
    /// restarted conversation's current id and title.
    pub fn meta(&self) -> Meta {
        self.meta.lock().unwrap().clone()
    }

    /// Saves the conversation as it is now. Nothing is written until it
    /// has a message; one rewound to its start is no longer saved.
    pub fn save(&self, messages: &[Message], model: &str) -> Result<()> {
        let mut meta = self.meta.lock().unwrap();
        if messages.is_empty() {
            return self.store.clear(&meta.id);
        }
        meta.model = model.to_string();
        meta.updated = now();
        meta.messages = messages.len();
        self.store.save(&meta, messages)?;
        meta.received.clear();
        Ok(())
    }

    pub fn save_from(
        &self,
        tail: &[Message],
        from: usize,
        total: usize,
        model: &str,
    ) -> Result<()> {
        let mut meta = self.meta.lock().unwrap();
        if total == 0 {
            return self.store.clear(&meta.id);
        }
        meta.model = model.to_string();
        meta.updated = now();
        meta.messages = total;
        self.store.save_from(&meta, tail, from, total)?;
        meta.received.clear();
        Ok(())
    }

    /// The subagents saved with this conversation.
    pub fn subagents(&self) -> Result<Vec<Value>> {
        self.store.load_subagents(&self.id())
    }

    /// See [`Backend::save_subagent`].
    pub fn save_subagent(
        &self,
        position: usize,
        subagent: &Value,
        transcript: &TranscriptWrite,
        messages: Option<&[Message]>,
    ) -> Result<bool> {
        self.store
            .save_subagent(&self.id(), position, subagent, transcript, messages)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_subagent_from(
        &self,
        position: usize,
        subagent: &Value,
        transcript: &TranscriptWrite,
        tail: &[Message],
        from: usize,
        total: usize,
        generation: u64,
    ) -> Result<bool> {
        self.store.save_subagent_from(
            &self.id(),
            position,
            subagent,
            transcript,
            tail,
            from,
            total,
            generation,
        )
    }

    pub fn subagent_messages(&self, position: usize) -> Result<Vec<Message>> {
        self.store.load_subagent_messages(&self.id(), position)
    }

    fn id(&self) -> String {
        self.meta.lock().unwrap().id.clone()
    }

    pub fn received(&self, receipts: Vec<i64>) {
        if !receipts.is_empty() {
            self.meta.lock().unwrap().received.extend(receipts);
        }
    }

    /// A changed instruction section explicitly supersedes the seeded prefix.
    pub(crate) fn refresh_instructions(&self, system: &str) {
        self.meta.lock().unwrap().system = Some(system.to_owned());
    }

    pub fn seed_setup(&self, system: &str, tools: Vec<String>, effort: Option<String>) {
        let mut meta = self.meta.lock().unwrap();
        if meta.system.is_none() {
            meta.system = Some(system.to_owned());
        }
        if meta.tools.is_none() {
            meta.tools = Some(tools);
        }
        if meta.effort.is_none() {
            meta.effort = effort;
        }
    }

    /// Sets the session effort override recorded on the next save; `None`
    /// restores the configured effort.
    pub fn set_effort(&self, effort: Option<String>) {
        self.meta.lock().unwrap().effort = effort;
    }
}

impl Recorder {
    pub fn new(store: Store, cwd: String) -> Self {
        let meta = Meta {
            id: String::new(),
            archived: false,
            cwd,
            title: String::new(),
            model: String::new(),
            system: None,
            tools: None,
            effort: None,
            browser_mode: None,
            project_id: None,
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 0,
            updated: 0,
            messages: 0,
            elapsed: 0,
            worktree: None,
        };
        let recorder = Self {
            saver: Autosave {
                store,
                meta: Arc::new(Mutex::new(meta)),
            },
        };
        recorder.restart();
        recorder
    }

    pub fn store(&self) -> &Store {
        &self.saver.store
    }

    pub fn meta(&self) -> Meta {
        self.saver.meta.lock().unwrap().clone()
    }

    /// The handle the agent saves through during a turn.
    pub fn autosave(&self) -> Autosave {
        self.saver.clone()
    }

    /// The file the conversation is saved to (once it has a message).
    pub fn file(&self) -> Option<PathBuf> {
        self.saver
            .store
            .transcript(&self.saver.meta.lock().unwrap().id)
    }

    /// Records a new conversation from here on, e.g. after `/clear`; the
    /// previous one stays saved. Changed in place, for [`Autosave`]s too.
    pub fn restart(&self) {
        let mut meta = self.saver.meta.lock().unwrap();
        *meta = Meta {
            id: new_id(),
            archived: false,
            created: now(),
            title: String::new(),
            system: None,
            tools: None,
            elapsed: 0,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            ..meta.clone()
        };
    }

    /// Continues recording a resumed conversation, now in this directory.
    pub fn resume(&self, resumed: Meta) {
        let mut meta = self.saver.meta.lock().unwrap();
        *meta = Meta {
            cwd: std::mem::take(&mut meta.cwd),
            ..resumed
        };
    }

    /// Sets the conversation's title as given, for a title chosen by the user
    /// or generated for the conversation rather than derived from a prompt.
    pub fn set_title_text(&self, title: &str) {
        self.saver.meta.lock().unwrap().title = title.trim().to_string();
    }

    /// Titles the conversation after its first prompt.
    pub fn set_title(&self, line: &str) {
        let first = line
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        self.saver.meta.lock().unwrap().title = crate::util::ellipsize(first, 80);
    }

    /// Records how long the last finished run took, written on the next save.
    pub fn set_elapsed(&self, seconds: u64) {
        self.saver.meta.lock().unwrap().elapsed = seconds;
    }

    /// Records the conversation's request prefix the first time it is
    /// known, so later saves never overwrite it as autosaves run.
    pub fn seed_setup(&self, system: &str, tools: Vec<String>, effort: Option<String>) {
        self.saver.seed_setup(system, tools, effort);
    }

    /// Sets the session effort override recorded on the next save; `None`
    /// restores the configured effort.
    pub fn set_effort(&self, effort: Option<String>) {
        self.saver.set_effort(effort);
    }

    pub fn set_browser_mode(&self, mode: Option<String>) {
        self.saver.meta.lock().unwrap().browser_mode = mode;
    }

    pub fn set_project_id(&self, id: Option<String>) {
        self.saver.meta.lock().unwrap().project_id = id;
    }

    pub fn set_parent_session(&self, id: Option<String>) {
        self.saver.meta.lock().unwrap().parent_session_id = id;
    }

    pub fn set_interrupted(&self, value: bool) {
        self.saver.meta.lock().unwrap().interrupted = value;
    }

    pub fn set_orchestrator(&self, enabled: bool) {
        self.saver.meta.lock().unwrap().orchestrator = enabled;
    }

    /// Saves or clears the conversation's worktree checkout for recovery.
    pub fn set_worktree(&self, worktree: Option<Value>) {
        self.saver.meta.lock().unwrap().worktree = worktree;
    }

    /// Saves the conversation as it is now; see [`Autosave::save`].
    pub fn save(&self, messages: &[Message], model: &str) -> Result<()> {
        self.saver.save(messages, model)
    }

    /// Keep a desktop session as the owner of its failed request trace,
    /// with no messages to replay into the model on retry.
    pub fn save_failed_empty(&self, model: &str) -> Result<()> {
        let mut meta = self.saver.meta.lock().unwrap();
        meta.model = model.to_owned();
        meta.updated = now();
        meta.messages = 0;
        self.saver.store.save(&meta, &[])?;
        meta.received.clear();
        Ok(())
    }

    /// The trajectory events saved for this conversation, oldest first.
    pub fn trajectory(&self) -> Result<Vec<Value>> {
        self.saver
            .store
            .load_trajectory(&self.saver.meta.lock().unwrap().id)
    }

    /// Replaces what is saved for this conversation's trajectory.
    pub fn save_trajectory(&self, events: &[Value]) -> Result<()> {
        self.saver
            .store
            .save_trajectory(&self.saver.meta.lock().unwrap().id, events)
    }

    /// Adds trajectory events after the ones already saved.
    pub fn append_trajectory(&self, events: &[Value]) -> Result<()> {
        self.saver
            .store
            .append_trajectory(&self.saver.meta.lock().unwrap().id, events)
    }

    /// Clears the saved trajectory.
    pub fn clear_trajectory(&self) -> Result<()> {
        self.saver
            .store
            .clear_trajectory(&self.saver.meta.lock().unwrap().id)
    }
}

fn read_header(path: &Path) -> Result<Meta> {
    let mut line = String::new();
    BufReader::new(std::fs::File::open(path)?).read_line(&mut line)?;
    file_meta(&line, path)
}

fn file_meta(line: &str, path: &Path) -> Result<Meta> {
    let mut meta = parse_header(line)?;
    meta.archived = path.with_extension("jsonl.archived").is_file();
    Ok(meta)
}

fn parse_header(line: &str) -> Result<Meta> {
    let v: Value = serde_json::from_str(line).context("bad session header")?;
    if v["version"].as_u64() != Some(VERSION) {
        bail!("unsupported session version {}", v["version"]);
    }
    let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let id = text("id");
    if id.is_empty() {
        bail!("session header has no id");
    }
    let browser_mode = match v.get("browser_mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(mode)) => Some(mode.clone()),
        Some(_) => bail!("session browser_mode must be a string or null"),
    };
    let project_id = match v.get("project_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.clone()),
        Some(_) => bail!("session project_id must be a string or null"),
    };
    let optional_text = |k: &str| match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => bail!("session {k} must be a string or null"),
    };
    let system = optional_text("system")?;
    let effort = optional_text("effort")?;
    let tools = match v.get("tools") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                names.push(
                    item.as_str()
                        .ok_or_else(|| anyhow::anyhow!("session tools must be strings"))?
                        .to_owned(),
                );
            }
            Some(names)
        }
        Some(_) => bail!("session tools must be an array or null"),
    };
    Ok(Meta {
        id,
        archived: false,
        cwd: text("cwd"),
        title: text("title"),
        model: text("model"),
        system,
        tools,
        effort,
        browser_mode,
        project_id,
        orchestrator: v["orchestrator"].as_bool().unwrap_or(false),
        parent_session_id: v["parent_session_id"].as_str().map(str::to_owned),
        interrupted: v["interrupted"].as_bool().unwrap_or(false),
        received: Vec::new(),
        created: v["created"].as_u64().unwrap_or(0),
        updated: v["updated"].as_u64().unwrap_or(0),
        messages: v["messages"].as_u64().unwrap_or(0) as usize,
        elapsed: v["elapsed"].as_u64().unwrap_or(0),
        worktree: v.get("worktree").filter(|w| w.is_object()).cloned(),
    })
}

pub fn message_json(m: &Message) -> Value {
    let mut v = json!({"role": m.role, "content": m.content});
    if let Some(source) = &m.source {
        v["source"] = json!(source);
    }
    if let Some(at) = m.at {
        v["at"] = json!(at);
    }
    v
}

pub fn parse_message(v: Value) -> Result<Message> {
    let role = match v["role"].as_str() {
        Some("user") => "user",
        Some("assistant") => "assistant",
        other => bail!("unknown role {other:?}"),
    };
    let Some(content) = v["content"].as_array() else {
        bail!("message has no content")
    };
    Ok(Message {
        role,
        content: content.clone(),
        source: v["source"].as_str().map(String::from),
        at: v["at"].as_u64(),
    })
}

/// Unix seconds now.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// The header for a fork of `source`: a new id, a title marked `(fork)`
/// within the header's 80 characters, `cwd`, the current time, no elapsed
/// time, and the source's model and tool set.
pub fn fork_meta(source: &Meta, cwd: String, messages: usize) -> Meta {
    let now = now();
    Meta {
        id: new_id(),
        archived: false,
        cwd,
        title: fork_title(&source.title),
        model: source.model.clone(),
        system: source.system.clone(),
        tools: source.tools.clone(),
        effort: source.effort.clone(),
        browser_mode: source.browser_mode.clone(),
        project_id: source.project_id.clone(),
        orchestrator: source.orchestrator,
        parent_session_id: None,
        interrupted: false,
        received: Vec::new(),
        created: now,
        updated: now,
        messages,
        elapsed: 0,
        worktree: None,
    }
}

/// Marks a forked conversation apart from its source in the session list.
pub fn fork_title(title: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        return String::new();
    }
    format!("{} (fork)", crate::util::ellipsize(title, 72))
}

/// A new session id: the UTC start time, sortable, plus a random suffix
/// (`20260925-143012-3fa9`).
pub fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since.as_secs();
    let (y, m, d) = civil_from_days((secs / 86400) as i64);
    let t = secs % 86400;
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(since.as_nanos());
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}-{:04x}",
        t / 3600,
        t / 60 % 60,
        t % 60,
        h.finish() & 0xffff
    )
}

/// Days since 1970-01-01 to a (year, month, day) date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `90` seconds ago -> `1m ago`.
pub fn ago(then: u64, now: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..60 => "just now".to_string(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

/// How a run should pick up an earlier conversation.
#[derive(Debug, Clone, PartialEq)]
pub enum Resume {
    /// `--continue`: the latest one in this directory.
    Latest,
    /// `--resume` alone: choose from a list.
    Pick,
    /// `--resume <id>`.
    Id(String),
}

/// Takes `-c`/`--continue` and `-r`/`--resume [id]` out of the command
/// line; the rest is the one-shot prompt. `--resume` takes the next
/// argument as the id, so a one-shot prompt after it needs the id too.
pub fn parse_args(args: Vec<String>) -> Result<(Option<Resume>, Vec<String>)> {
    let mut resume = None;
    let mut rest = Vec::new();
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        let this = match arg.as_str() {
            "-c" | "--continue" => Resume::Latest,
            "-r" | "--resume" => match args.next_if(|a| !a.starts_with('-')) {
                Some(id) => Resume::Id(id),
                None => Resume::Pick,
            },
            _ => match arg.strip_prefix("--resume=") {
                Some(id) => Resume::Id(id.to_string()),
                None => {
                    rest.push(arg);
                    continue;
                }
            },
        };
        if resume.replace(this).is_some() {
            bail!("give only one of --continue and --resume");
        }
    }
    Ok((resume, rest))
}

#[cfg(test)]
mod trajectory_tests;

#[cfg(test)]
mod meta_tests {
    use super::*;
    use serde_json::json;

    fn meta() -> Meta {
        Meta {
            id: "setup".into(),
            archived: false,
            cwd: "/w".into(),
            title: "t".into(),
            model: "test/model".into(),
            system: Some("cached system".into()),
            tools: Some(vec!["read".into(), "bash".into()]),
            effort: Some("high".into()),
            browser_mode: None,
            project_id: None,
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 1,
            updated: 2,
            messages: 0,
            elapsed: 0,
            worktree: None,
        }
    }

    #[test]
    fn header_round_trips_prompt_setup_and_effort() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let meta = meta();
        let message = Message::user(vec![json!({"type": "text", "text": "hi"})]);
        store.save(&meta, std::slice::from_ref(&message)).unwrap();
        let (loaded, messages) = store.load(&meta.id).unwrap();
        assert_eq!(loaded.system, meta.system);
        assert_eq!(loaded.tools, meta.tools);
        assert_eq!(loaded.effort, meta.effort);
        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn legacy_header_without_setup_still_loads() {
        let old = json!({
            "version": VERSION,
            "id": "old",
            "cwd": "/w",
            "title": "t",
            "model": "m",
            "created": 1,
            "updated": 2,
            "messages": 0,
            "elapsed": 0
        });
        let meta = parse_header(&old.to_string()).unwrap();
        assert_eq!(meta.id, "old");
        assert!(meta.system.is_none());
        assert!(meta.tools.is_none());
        assert!(meta.effort.is_none());
    }

    #[test]
    fn fork_copies_the_prompt_setup_and_effort() {
        let fork = fork_meta(&meta(), "/other".into(), 3);
        assert_eq!(fork.system.as_deref(), Some("cached system"));
        assert_eq!(
            fork.tools,
            Some(vec!["read".to_string(), "bash".to_string()])
        );
        assert_eq!(fork.effort.as_deref(), Some("high"));
    }

    #[test]
    fn recorder_seeds_setup_once_and_tracks_effort() {
        let dir = tempfile::tempdir().unwrap();
        let rec = Recorder::new(Store::new(dir.path()), "/w".into());
        rec.seed_setup("first system", vec!["read".into()], Some("high".into()));
        rec.seed_setup("second system", vec!["bash".into()], Some("low".into()));
        rec.set_effort(Some("max".into()));
        let meta = rec.meta();
        assert_eq!(meta.system.as_deref(), Some("first system"));
        assert_eq!(meta.tools, Some(vec!["read".to_string()]));
        assert_eq!(meta.effort.as_deref(), Some("max"));
        rec.set_effort(None);
        assert!(rec.meta().effort.is_none());
    }

    /// The file backend keeps a subagent in one record, so the transcript a
    /// save writes separately goes back into it.
    #[test]
    fn file_backend_keeps_the_transcript_in_the_subagent_record() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let meta = meta();
        let message = Message::user(vec![json!({"type": "text", "text": "hi"})]);
        store.save(&meta, std::slice::from_ref(&message)).unwrap();
        let record = json!({"id": "explore-1", "status": "running", "position": 0});
        let entries = vec![
            json!({"type": "user", "text": "go"}),
            json!({"type": "tool", "id": "t1", "name": "bash", "input": {}}),
        ];
        assert!(
            store
                .save_subagent(
                    &meta.id,
                    0,
                    &record,
                    &TranscriptWrite::full(entries.clone(), 1),
                    None
                )
                .unwrap()
        );
        let loaded = store.load_subagents(&meta.id).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0]["id"], json!("explore-1"));
        assert_eq!(loaded[0]["transcript"], json!(entries));
        // A backend that keeps the record whole is always handed every entry.
        assert!(TranscriptWrite::delta(2, Vec::new(), 1).ordered().is_none());
    }
}
