//! Checkpoints, for `/rewind`: each prompt the user sends starts one, and
//! before `edit` or `write` first changes a file after it, the file is kept
//! as it was, so the code can be put back the way it was before any prompt.
//! Successful tool writes also retain the last text version for turn review.
//! Changes made any other way (`bash`, an MCP tool, the user's editor) are
//! not tracked.
//!
//! Rewind uses active message indices. Compaction moves prompts to the
//! transcript archive, where their reviews remain available. Save both with
//! the saved session, in `~/.harness/file-history/<session id>/`: a file per
//! kept version, named after its contents, and `checkpoints.json`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::llm::Message;

/// Bumped when `checkpoints.json` changes incompatibly.
const VERSION: u64 = 1;
const MAX_REVIEW_BYTES: usize = 2 * 1024 * 1024;
const LIST_FILE: &str = "checkpoints.json";

tokio::task_local! {
    static CURRENT: Arc<FileHistory>;
}

/// Runs `future`, a turn of the conversation that keeps `history`, so the
/// files its tools change are kept there.
pub async fn scope<F: Future>(history: Arc<FileHistory>, future: F) -> F::Output {
    // Inbox-only turns can enter without begin(), including after cancellation.
    history.state.lock().unwrap().writing_archived = false;
    CURRENT.scope(history, future).await
}

/// Keeps `path` as it is now in the running turn's checkpoint, if this is
/// its first change since; call it before changing the file.
pub async fn before_change(path: &Path) {
    if let Ok(history) = CURRENT.try_with(Clone::clone) {
        history.keep(path).await;
    }
}

/// Only successful writes belong in a review. Capture the bytes the tool
/// wrote, so neither a later turn nor an editor save changes the result.
pub fn after_change(path: &Path, bytes: &[u8]) {
    let _ = CURRENT.try_with(|history| history.record_write(path, bytes));
}

/// `~/.harness/file-history/<id>`, where a saved session's checkpoints go.
pub fn session_dir(id: &str) -> Option<PathBuf> {
    crate::util::harness_home().map(|dir| dir.join("file-history").join(id))
}

/// A prompt the conversation can be rewound to.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Checkpoint {
    /// Index in the history of the user message the prompt starts.
    pub message: usize,
    /// The prompt as the user typed it.
    pub prompt: String,
    /// Unix seconds.
    pub time: u64,
    /// Each file changed from this prompt until the next one, as it was
    /// before: the name of its kept version, or `None` if it did not exist.
    pub files: BTreeMap<PathBuf, Option<String>>,
    /// Message indices can be reused after a rewind. Old checkpoints lack a turn ID.
    pub turn: String,
    pub written: BTreeMap<PathBuf, WrittenFile>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WrittenFile {
    /// None for binary or oversized files.
    pub version: Option<String>,
    pub lines: Option<(usize, usize)>,
}

/// A file restoring the code would change.
#[derive(Debug, PartialEq)]
pub struct Change {
    pub path: PathBuf,
    /// What it is put back to; `None` removes it.
    pub before: Option<Arc<Vec<u8>>>,
    /// What it holds now; `None` if it does not exist.
    pub now: Option<Vec<u8>>,
}

/// One conversation's checkpoints.
#[derive(Default)]
pub struct FileHistory {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    checkpoints: Vec<Checkpoint>,
    review_pending: Option<String>,
    /// The running prompt was archived, but its tools are still writing.
    writing_archived: bool,
    /// Archived indices are absolute in the full transcript.
    compacted: Vec<Checkpoint>,
    /// Where kept versions and the checkpoint list are saved, if anywhere.
    dir: Option<PathBuf>,
    /// Kept versions not saved in `dir`, by name.
    unsaved: HashMap<String, Arc<Vec<u8>>>,
    dirty: bool,
}

impl State {
    fn current(&self) -> Option<&Checkpoint> {
        if self.writing_archived {
            self.compacted.last()
        } else {
            self.checkpoints.last()
        }
    }

    fn current_mut(&mut self) -> Option<&mut Checkpoint> {
        if self.writing_archived {
            self.compacted.last_mut()
        } else {
            self.checkpoints.last_mut()
        }
    }

    fn reviews(&self) -> impl Iterator<Item = &Checkpoint> {
        self.compacted.iter().chain(&self.checkpoints)
    }
}

impl FileHistory {
    /// Starts a checkpoint for the prompt at index `message` of the history;
    /// any at or after it are gone with the messages they referred to.
    pub fn begin(&self, message: usize, prompt: String) {
        let mut state = self.state.lock().unwrap();
        state.checkpoints.retain(|c| c.message < message);
        let time = crate::session::now();
        state.review_pending = None;
        state.writing_archived = false;
        state.checkpoints.push(Checkpoint {
            message,
            prompt,
            time,
            files: BTreeMap::new(),
            turn: crate::util::random_token(),
            written: BTreeMap::new(),
        });
        state.dirty = true;
    }

    /// The checkpoints, oldest first.
    pub fn checkpoints(&self) -> Vec<Checkpoint> {
        self.state.lock().unwrap().checkpoints.clone()
    }

    /// Chronological review history, including prompts no longer rewindable.
    pub fn review_checkpoints(&self) -> Vec<Checkpoint> {
        self.state.lock().unwrap().reviews().cloned().collect()
    }

    /// Normalize active indices to the same transcript coordinates as the archive.
    pub fn transcript_checkpoints(&self, archived: usize) -> Vec<Checkpoint> {
        let state = self.state.lock().unwrap();
        let mut all = state.compacted.clone();
        all.extend(state.checkpoints.iter().cloned().map(|mut c| {
            c.message += archived;
            c
        }));
        all
    }

    /// Forgets the checkpoints of messages from index `len` on, after the
    /// history was cut there.
    pub fn truncate(&self, len: usize) {
        let mut state = self.state.lock().unwrap();
        let before = state.checkpoints.len();
        state.checkpoints.retain(|c| c.message < len);
        if state.checkpoints.len() != before {
            state.dirty = true;
        }
    }

    /// Preserve every prompt boundary for replay, including turns without edits.
    /// Prompts in the retained suffix remain rewindable after the summary.
    pub fn rebase(&self, base: usize, count: usize, running: Option<usize>) {
        let mut state = self.state.lock().unwrap();
        state.writing_archived = running.is_some_and(|start| start < count)
            && (state.writing_archived
                || state
                    .checkpoints
                    .last()
                    .is_some_and(|c| Some(c.message) == running));
        for mut c in std::mem::take(&mut state.checkpoints) {
            if c.message >= count {
                c.message = c.message - count + 1;
                state.checkpoints.push(c);
            } else {
                c.message += base;
                state.compacted.push(c);
            }
        }
        state.dirty = true;
    }

    /// Forgets everything, for a new conversation; it is saved nowhere
    /// until [`FileHistory::set_dir`].
    pub fn clear(&self) {
        *self.state.lock().unwrap() = State::default();
    }

    async fn keep(&self, path: &Path) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let kept = |state: &State| state.current().is_none_or(|c| c.files.contains_key(&path));
        if kept(&self.state.lock().unwrap()) {
            return;
        }
        let version = match tokio::fs::read(&path).await {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // The change will fail too.
            Err(_) => return,
        };
        let name = version.map(|bytes| {
            let name = version_name(&bytes);
            self.keep_version(&name, &bytes);
            name
        });
        let mut state = self.state.lock().unwrap();
        if !kept(&state)
            && let Some(last) = state.current_mut()
        {
            last.files.insert(path, name);
            state.dirty = true;
        }
    }

    fn keep_version(&self, name: &str, bytes: &[u8]) {
        let dir = self.state.lock().unwrap().dir.clone();
        if !dir.is_some_and(|dir| write_version(&dir, name, bytes).is_ok()) {
            self.state
                .lock()
                .unwrap()
                .unsaved
                .insert(name.to_owned(), Arc::new(bytes.to_vec()));
        }
    }

    fn record_write(&self, path: &Path, bytes: &[u8]) {
        let Ok(path) = std::path::absolute(path) else {
            return;
        };
        let (turn, before) = {
            let state = self.state.lock().unwrap();
            let Some(c) = state.current() else {
                return;
            };
            let Some(before) = c.files.get(&path) else {
                return;
            };
            (c.turn.clone(), before.clone())
        };
        let name = version_name(bytes);
        let unchanged = before.as_ref() == Some(&name);
        let mut written = WrittenFile {
            version: None,
            lines: None,
        };
        if !unchanged
            && bytes.len() <= MAX_REVIEW_BYTES
            && !bytes.contains(&0)
            && let Ok(new) = std::str::from_utf8(bytes)
            && let Ok(original) = self.snapshot(before.as_deref())
            && !original.contains(&0)
            && let Ok(old) = std::str::from_utf8(&original)
        {
            let diff = similar::TextDiff::configure()
                .timeout(std::time::Duration::from_millis(200))
                .diff_lines(old, new);
            let mut lines = (0, 0);
            for op in diff
                .ops()
                .iter()
                .filter(|op| op.tag() != similar::DiffTag::Equal)
            {
                lines.0 += op.new_range().len();
                lines.1 += op.old_range().len();
            }
            self.keep_version(&name, bytes);
            written = WrittenFile {
                version: Some(name),
                lines: Some(lines),
            };
        }
        let mut state = self.state.lock().unwrap();
        if let Some(c) = state.current_mut().filter(|c| c.turn == turn) {
            if unchanged {
                c.written.remove(&path);
            } else {
                c.written.insert(path, written);
            }
            state.review_pending = Some(turn);
            state.dirty = true;
        }
    }

    /// Consume once, so a failed prompt that never began a checkpoint cannot
    /// republish the previous turn's edits.
    pub fn take_review(&self) -> Option<Checkpoint> {
        let mut state = self.state.lock().unwrap();
        let turn = state.review_pending.take()?;
        state
            .checkpoints
            .iter()
            .rev()
            .chain(state.compacted.iter().rev())
            .find(|c| c.turn == turn)
            .cloned()
    }

    pub fn turn_versions(&self, turn: &str, path: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
        let (before, after) = {
            let state = self.state.lock().unwrap();
            let checkpoint = state
                .checkpoints
                .iter()
                .chain(&state.compacted)
                .find(|c| c.turn == turn && !turn.is_empty())
                .context("找不到该轮记录")?;
            let before = checkpoint.files.get(path).context("该轮没有修改此文件")?;
            let after = checkpoint
                .written
                .get(path)
                .and_then(|w| w.version.clone())
                .context("没有可比较的文本快照")?;
            (before.clone(), after)
        };
        Ok((
            self.snapshot(before.as_deref())?,
            self.snapshot(Some(&after))?,
        ))
    }

    /// First version in this conversation. A newly created file starts empty.
    pub fn original(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        let version = self
            .state
            .lock()
            .unwrap()
            .reviews()
            .find_map(|c| c.files.get(path))
            .cloned();
        version.map(|v| self.snapshot(v.as_deref())).transpose()
    }

    fn snapshot(&self, version: Option<&str>) -> Result<Vec<u8>> {
        let Some(name) = version else {
            return Ok(Vec::new());
        };
        let state = self.state.lock().unwrap();
        anyhow::ensure!(
            name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
            "invalid checkpoint"
        );
        if let Some(bytes) = state.unsaved.get(name) {
            anyhow::ensure!(
                bytes.len() <= MAX_REVIEW_BYTES,
                "snapshot too large for a diff"
            );
            return Ok(bytes.as_ref().clone());
        }
        let file = state
            .dir
            .as_ref()
            .context("missing snapshot directory")?
            .join(name);
        drop(state);
        anyhow::ensure!(
            file.metadata()?.len() <= MAX_REVIEW_BYTES as u64,
            "snapshot too large for a diff"
        );
        Ok(std::fs::read(file)?)
    }

    /// What putting the code back the way it was before the prompt at
    /// `message` would change: every file changed since, as it was before
    /// its first change, unless it is that way now.
    pub fn changes(&self, message: usize) -> Result<Vec<Change>> {
        let mut first: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
        let (unsaved, dir) = {
            let state = self.state.lock().unwrap();
            for c in state.checkpoints.iter().filter(|c| c.message >= message) {
                for (path, version) in &c.files {
                    first.entry(path.clone()).or_insert_with(|| version.clone());
                }
            }
            (state.unsaved.clone(), state.dir.clone())
        };
        let mut changes = Vec::new();
        for (path, version) in first {
            let before = match version {
                None => None,
                Some(name) => Some(match unsaved.get(&name) {
                    Some(bytes) => bytes.clone(),
                    None => {
                        let file = dir.as_ref().map(|d| d.join(&name));
                        let read = file.and_then(|f| std::fs::read(f).ok());
                        Arc::new(read.with_context(|| {
                            format!("the kept version of {} is missing", path.display())
                        })?)
                    }
                }),
            };
            let now = std::fs::read(&path).ok();
            if now.as_deref() != before.as_deref().map(Vec::as_slice) {
                changes.push(Change { path, before, now });
            }
        }
        Ok(changes)
    }

    /// Saves kept versions and the checkpoint list to `dir` from here on,
    /// with those kept so far.
    pub fn set_dir(&self, dir: Option<PathBuf>) {
        let mut state = self.state.lock().unwrap();
        state.dir = dir;
        state.dirty = true;
        if let Some(dir) = state.dir.clone() {
            state
                .unsaved
                .retain(|name, bytes| write_version(&dir, name, bytes).is_err());
        }
    }

    /// Writes the checkpoint list, and the versions not saved yet, to the
    /// directory set; nothing without one, or before the first checkpoint.
    pub fn save(&self) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut state = self.state.lock().unwrap();
        let Some(dir) = state.dir.clone() else {
            return Ok(());
        };
        if !state.dirty && state.unsaved.is_empty() {
            return Ok(());
        }
        let list = dir.join(LIST_FILE);
        if state.checkpoints.is_empty() && state.compacted.is_empty() && !list.exists() {
            state.dirty = false;
            return Ok(());
        }
        state
            .unsaved
            .retain(|name, bytes| write_version(&dir, name, bytes).is_err());
        if !state.dirty {
            return Ok(());
        }
        let out = json!({
            "version": VERSION,
            "checkpoints": state.checkpoints,
            "compacted": state.compacted,
        })
        .to_string();
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let tmp = dir.join(format!("{LIST_FILE}.{}.tmp", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(out.as_bytes())
            .and_then(|()| file.sync_all())?;
        std::fs::rename(&tmp, &list).with_context(|| format!("writing {}", list.display()))?;
        state.dirty = false;
        Ok(())
    }

    /// Reads back the checkpoints saved in `dir` for the conversation
    /// `messages`, and saves to it from here on. Checkpoints that no longer
    /// match a prompt of it are left out.
    pub fn load(&self, dir: PathBuf, messages: &[Message]) -> Result<()> {
        let list = dir.join(LIST_FILE);
        let (checkpoints, compacted) = match std::fs::read_to_string(&list) {
            Ok(text) => parse_list(&text, messages)
                .with_context(|| format!("reading {}", list.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", list.display())),
        };
        *self.state.lock().unwrap() = State {
            checkpoints,
            compacted,
            dir: Some(dir),
            ..State::default()
        };
        Ok(())
    }
}

fn parse_list(text: &str, messages: &[Message]) -> Result<(Vec<Checkpoint>, Vec<Checkpoint>)> {
    let v: Value = serde_json::from_str(text)?;
    if v["version"].as_u64() != Some(VERSION) {
        bail!("unsupported version {}", v["version"]);
    }
    let Some(list) = v["checkpoints"].as_array() else {
        bail!("no checkpoint list")
    };
    // Older v1 files contain only the active list.
    let archived = v["compacted"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    Ok((
        parse_checkpoints(list, Some(messages)),
        parse_checkpoints(archived, None),
    ))
}

fn parse_checkpoints(list: &[Value], messages: Option<&[Message]>) -> Vec<Checkpoint> {
    let mut checkpoints = Vec::new();
    for c in list {
        let Some(message) = c["message"].as_u64().map(|m| m as usize) else {
            continue;
        };
        if let Some(messages) = messages
            && messages.get(message).is_none_or(|m| m.role != "user")
        {
            continue;
        }
        let files = c["files"].as_object().into_iter().flatten();
        let files = files
            .map(|(path, name)| (PathBuf::from(path), name.as_str().map(String::from)))
            .collect();
        let prompt = c["prompt"].as_str().unwrap_or_default().to_string();
        checkpoints.push(Checkpoint {
            message,
            prompt,
            time: c["time"].as_u64().unwrap_or(0),
            files,
            turn: c["turn"].as_str().unwrap_or_default().to_owned(),
            written: serde_json::from_value(c["written"].clone()).unwrap_or_default(),
        });
    }
    checkpoints
}

/// Puts back the files in `changes`, going on past failures; says which
/// failed and why.
pub fn restore(changes: &[Change]) -> Result<()> {
    let mut failed = Vec::new();
    for change in changes {
        let path = &change.path;
        let result = match &change.before {
            Some(bytes) => path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(path, bytes.as_slice())),
            None => match std::fs::remove_file(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
        };
        if let Err(e) = result {
            failed.push(format!("{}: {e}", path.display()));
        }
    }
    if !failed.is_empty() {
        bail!("could not restore {}", failed.join("; "));
    }
    Ok(())
}

/// A name for a file's contents: their FNV-1a hash and length, so the same
/// contents are kept once.
fn version_name(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}-{}", bytes.len())
}

/// Saves a kept version in `dir`, unless it is there already.
fn write_version(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(name);
    if path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    std::fs::rename(&tmp, &path)
}
