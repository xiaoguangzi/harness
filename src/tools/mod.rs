//! Tool abstraction and registry.
//!
//! A tool exposes a name, a description and a JSON schema to the model, and
//! executes a JSON input into a result. Adding a built-in tool means
//! implementing [`Tool`] and registering it in [`ToolRegistry::with_defaults`];
//! MCP and skill tools are registered at startup from configuration.

pub mod bash;
pub mod code;
mod edit;
pub mod fork;
mod glob;
mod grep;
pub mod office;
pub mod office_create;
mod read;
pub mod shells;
pub mod snapshot;
pub(crate) mod spill;
pub mod workdir;
pub mod scheduling;
pub(crate) mod progress;
pub mod question;
mod wait;
#[allow(dead_code)] // `todo_write` isn't registered; see `with_defaults`
pub mod todo;
pub mod tool_search;
pub mod web_fetch;
pub mod deepseek;
pub mod install_skill;
mod write;

pub use bash::BashTool;
pub(crate) use bash::KillGroup;
pub use edit::EditTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use read::ReadTool;
pub(crate) use read::number_lines;
pub use shells::{BashOutputTool, KillShellTool};
pub use wait::WaitTasksTool;
#[allow(unused_imports)]
pub use todo::TodoTool;
pub use write::WriteTool;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use async_trait::async_trait;

use crate::llm::ToolDef;
use serde_json::{Map, Value, json};

/// Result of running a tool, sent back to the model as a `tool_result` block.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    /// Anthropic `image` or `document` content blocks sent alongside the
    /// text.
    pub images: Vec<Value>,
    /// A file the tool changed, for the frontend to show as a diff; not
    /// sent to the model.
    pub change: Option<Box<FileChange>>,
    /// Deferred tools to load, sent as `tool_reference` blocks in place of
    /// the text, which is then only for the user (see [`tool_search`]).
    pub references: Vec<String>,
    /// What a `code` script gets in place of the text, when the text is a
    /// listing a script would otherwise have to parse (`glob`'s paths).
    pub value: Option<Box<Value>>,
    /// Directory instructions a script must pass on even if it only
    /// prints a handful of the file's lines.
    pub notes: Option<String>,
}

/// A file's contents before and after a tool changed it.
#[derive(Debug, Clone, PartialEq)]
pub struct FileChange {
    pub path: String,
    /// `None` for a file the tool created.
    pub before: Option<String>,
    pub after: String,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false, images: Vec::new(), change: None, references: Vec::new(), value: None, notes: None }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self { is_error: true, ..Self::ok(content) }
    }

    /// With `value` for a `code` script.
    pub fn with_value(self, value: Value) -> Self {
        Self { value: Some(Box::new(value)), ..self }
    }

    pub fn with_change(self, change: FileChange) -> Self {
        Self { change: Some(Box::new(change)), ..self }
    }

    /// The `content` field of the `tool_result` block.
    pub fn to_result_content(&self) -> Value {
        if !self.references.is_empty() {
            return self.references.iter().map(|name| json!({"type": "tool_reference", "tool_name": name})).collect();
        }
        if self.images.is_empty() {
            return Value::String(self.content.clone());
        }
        let mut blocks = Vec::with_capacity(self.images.len() + 1);
        if !self.content.is_empty() {
            blocks.push(json!({"type": "text", "text": self.content}));
        }
        blocks.extend(self.images.iter().cloned());
        Value::Array(blocks)
    }
}

/// The text of a `tool_result` block's `content`, to show it again: its
/// text blocks, or what `tool_search` loaded.
pub fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) if blocks.iter().any(|b| b["type"] == "tool_reference") => {
            let names: Vec<&str> = blocks.iter().filter_map(|b| b["tool_name"].as_str()).collect();
            format!("Loaded {}", names.join(", "))
        }
        Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn full_name(&self) -> &str { self.name() }
    fn approval(&self) -> crate::extensions::mcp::Approval { crate::extensions::mcp::Approval::Auto }
    fn description(&self) -> &str;
    fn input_schema(&self) -> Value;
    /// Whether the API streams this tool's input unbuffered. When true the
    /// API skips input validation, so `run` must validate strictly.
    fn eager_input_streaming(&self) -> bool {
        true
    }
    /// Whether the tool never modifies anything. Read-only agents only get
    /// tools that return true; unknown tools default to false.
    fn read_only(&self) -> bool {
        false
    }
    /// Whether the tool may be deferred: once the definitions of such tools
    /// would take much of the context, the model sees only their names
    /// until it loads them with [`tool_search`].
    fn deferred(&self) -> bool {
        false
    }
    /// Read-only tools may overlap. Unknown mutations own the workspace.
    /// Orchestrators acquire guards through the tools they invoke instead.
    fn access(&self, _input: &Value) -> scheduling::Access {
        if self.read_only() { scheduling::Access::Concurrent } else { scheduling::Access::Workspace }
    }
    /// Renames the parameters a model gave under the Claude Code tool's
    /// names (`file_path`) to this tool's own, and drops those it has no use
    /// for: models trained on Claude Code's transcripts reach for them.
    fn normalize_input(&self, _input: &mut Map<String, Value>) {}
    async fn run(&self, input: Value) -> ToolOutput;
}

/// Name-keyed set of tools. A `BTreeMap` keeps the tool list order stable
/// across requests, which keeps the prompt-cache prefix stable.
#[derive(Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    /// The tracker the file tools share, if they are registered.
    files: Option<FileTracker>,
    /// Whether the conversation's model accepts images and PDFs; `read`
    /// extracts PDF text instead of returning a document block when false.
    multimodal: bool,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self { tools: BTreeMap::new(), files: None, multimodal: true }
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// The built-in tools. `files` is shared with `@file` mentions, so a file
    /// attached by the user counts as read.
    pub fn with_defaults(files: FileTracker) -> Self {
        let mut registry = Self::new();
        registry.register(BashTool);
        registry.register(BashOutputTool);
        registry.register(KillShellTool);
        registry.register(WaitTasksTool);
        registry.register(question::AskUserQuestionTool);
        registry.register(GrepTool);
        registry.register(GlobTool);
        // `todo_write` is off: current models plan well enough without it. The tool, its
        // rendering and its compaction handling stay, so re-enabling it is this one line.
        // registry.register(TodoTool);
        registry.register(ReadTool::new(files.clone()));
        registry.register(EditTool::new(files.clone()));
        registry.register(WriteTool::new(files.clone()));
        registry.register(office_create::OfficeCreateTool::new(files.clone()));
        registry.register(web_fetch::WebFetchTool::new());
        registry.register(deepseek::DeepSeekSearch);
        registry.register(deepseek::DeepSeekFetch);
        registry.register(install_skill::InstallSkillTool);
        registry.files = Some(files);
        registry
    }

    /// Tells `read` whether the conversation's model accepts images and PDFs.
    /// When false, `read` extracts PDF text instead of returning a document
    /// block. Rebuilds `code` when the flag changes, so its `read` matches.
    pub fn set_multimodal(&mut self, on: bool) {
        if self.multimodal == on {
            return;
        }
        self.multimodal = on;
        let files = self.files.clone().unwrap_or_default();
        if self.get("read").is_some() {
            self.register(ReadTool::new_with(files, on));
        }
        if self.get(code::NAME).is_some() {
            self.register(code::CodeTool::new(self));
        }
    }

    /// Gives the file tools present (`read`, `edit`, `write`) the tracker
    /// `files`, e.g. a subagent's own.
    pub fn track_files(&mut self, files: &FileTracker) {
        if self.get("read").is_some() {
            self.register(ReadTool::new_with(files.clone(), self.multimodal));
        }
        if self.get("edit").is_some() {
            self.register(EditTool::new(files.clone()));
        }
        if self.get("write").is_some() {
            self.register(WriteTool::new(files.clone()));
        }
        self.files = Some(files.clone());
        // `code` calls the file tools it was built with.
        if self.get(code::NAME).is_some() {
            self.register(code::CodeTool::new(self));
        }
    }

    /// Gives `code`, if there is one, a new context, so nothing an earlier
    /// conversation's scripts defined is left.
    pub fn renew_code(&mut self) {
        if self.get(code::NAME).is_some() {
            self.register(code::CodeTool::new(self));
        }
    }

    /// The tracker of the file tools, e.g. to re-attach the files read
    /// most recently after compacting the conversation.
    pub fn files(&self) -> Option<&FileTracker> {
        self.files.as_ref()
    }

    pub fn register(&mut self, tool: impl Tool + 'static) {
        self.register_arc(Arc::new(tool));
    }

    pub fn register_arc(&mut self, tool: Arc<dyn Tool>) {
        if self.tools.contains_key(tool.name()) && tool.name().starts_with("mcp__") {
            eprintln!("warning: duplicate MCP tool `{}`; keeping the first registered tool", tool.name());
            return;
        }
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name)
    }

    /// Keeps only the tools for which `keep` returns true. `code` is built
    /// again from those kept, so it never calls a tool the registry lost,
    /// and is kept if `keep` takes it as rebuilt (read-only, say, once only
    /// read-only tools are left).
    pub fn retain(&mut self, mut keep: impl FnMut(&dyn Tool) -> bool) {
        let code = self.tools.remove(code::NAME);
        self.tools.retain(|_, t| keep(t.as_ref()));
        if code.is_some() {
            let rebuilt = code::CodeTool::new(self);
            if keep(&rebuilt) {
                self.register(rebuilt);
            }
        }
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    /// Tool definitions for the model.
    ///
    /// `eager_input_streaming` lets an Anthropic API stream large inputs
    /// (e.g. file contents for `write`) as they are generated. The API then
    /// no longer validates the input, so built-in tools deserialize into a
    /// strict struct before running; MCP tools, whose schemas are arbitrary,
    /// leave it off so the API validates their input.
    ///
    /// With `tool_search` registered, the tools that may be deferred are.
    pub fn definitions(&self) -> Vec<ToolDef> {
        let search = self.tools.contains_key(tool_search::NAME);
        self.tools.values().map(|t| definition(t.as_ref(), search && t.deferred())).collect()
    }

    /// The definitions of the tools that may be deferred.
    pub fn deferrable(&self) -> Vec<ToolDef> {
        self.tools.values().filter(|t| t.deferred()).map(|t| definition(t.as_ref(), true)).collect()
    }

    /// Makes `input` what the tool `name` takes, before hooks, permissions
    /// and the tool see the call: what [`Tool::normalize_input`] renames,
    /// and booleans and integers its schema asks for given as strings
    /// (`"true"`, `"80"`) as such.
    pub fn normalize_input(&self, name: &str, input: &mut Value) {
        let (Some(tool), Some(object)) = (self.tools.get(name), input.as_object_mut()) else { return };
        tool.normalize_input(object);
        let schema = tool.input_schema();
        for (key, value) in object.iter_mut() {
            let Some(text) = value.as_str() else { continue };
            let typed = match schema["properties"][key]["type"].as_str() {
                Some("boolean") => text.parse::<bool>().ok().map(Value::from),
                Some("integer") => text.parse::<i64>().ok().map(Value::from),
                _ => None,
            };
            if let Some(typed) = typed {
                *value = typed;
            }
        }
    }

    pub async fn run(&self, name: &str, input: Value) -> ToolOutput {
        match self.tools.get(name) {
            Some(tool) => {
                let _guard = match scheduling::acquire(tool.access(&input)).await {
                    Ok(guard) => guard,
                    Err(held) => return ToolOutput::error(held),
                };
                tool.run(input).await
            }
            None => ToolOutput::error(format!("Unknown tool: {name}")),
        }
    }
}

fn definition(tool: &dyn Tool, defer_loading: bool) -> ToolDef {
    ToolDef {
        name: tool.name().to_string(),
        description: tool.description().to_string(),
        input_schema: tool.input_schema(),
        eager_input_streaming: tool.eager_input_streaming(),
        defer_loading,
    }
}

/// Keep at most `max` bytes of `s`, cutting on a char boundary and noting
/// how much was dropped.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let dropped = s.len() - end;
    if dropped == 0 {
        return s.to_string();
    }
    format!("{}\n... [truncated {dropped} bytes]", &s[..end])
}

/// Moves `input[from]` to `input[to]`, unless both are given: the tool then
/// refuses `from` as unknown.
pub(crate) fn rename(input: &mut Map<String, Value>, from: &str, to: &str) {
    if !input.contains_key(to)
        && let Some(value) = input.remove(from)
    {
        input.insert(to.into(), value);
    }
}

/// Parses tool input into its typed form; unknown fields are rejected by
/// `#[serde(deny_unknown_fields)]` on each input struct.
pub(crate) fn parse_input<T: serde::de::DeserializeOwned>(input: Value) -> Result<T, ToolOutput> {
    serde_json::from_value(input).map_err(|e| ToolOutput::error(format!("Invalid input: {e}")))
}

/// Remembers which files the model has read, and how they were at that
/// point ([`Stamp`]), so edits reject stale files and replacements require
/// a complete read.
#[derive(Clone, Default)]
pub struct FileTracker {
    /// Each file's stamp when it was recorded, and a counter value saying
    /// how recently that was.
    seen: Arc<Mutex<Seen>>,
}

/// Held while a tool checks, changes and records a file, so changes to the
/// same file apply one after another: calls from one response, and those of
/// agents running at once (subagents, web tasks), each with its own tracker.
/// Without it, an agent could write a file over another's change that
/// landed after its check.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Files past this size are told apart by time and size only.
const HASHED_BYTES: u64 = 8 << 20;

/// What tells whether a file changed. Its modification time alone misses a
/// change within the same tick: Linux stamps files from a coarse clock, so
/// two writes a millisecond apart often get one time. Its size and a hash
/// of its contents catch those.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
    hash: Option<u64>,
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let contents = (meta.is_file() && meta.len() <= HASHED_BYTES).then(|| std::fs::read(path).ok()).flatten();
        let hash = contents.map(|bytes| {
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(&bytes, &mut hasher);
            std::hash::Hasher::finish(&hasher)
        });
        Some(Self { modified: meta.modified().ok(), len: meta.len(), hash })
    }
}

#[derive(Default)]
struct Seen {
    files: HashMap<PathBuf, SeenFile>,
    counter: u64,
    /// The `AGENTS.md` files of subdirectories the model was shown.
    notes: HashSet<PathBuf>,
}

struct SeenFile {
    stamp: Option<Stamp>,
    /// When it was recorded, larger being later.
    at: u64,
    /// Whether the model was shown all of the file, not just some lines.
    whole: bool,
}

impl FileTracker {
    /// One key for every name a file has: absolute, without `.` or `..`,
    /// with symlinks resolved. A path that does not exist yet resolves its
    /// nearest existing ancestor and keeps the rest lexically.
    fn key(path: &Path) -> PathBuf {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if let Ok(canonical) = std::fs::canonicalize(&absolute) {
            return canonical;
        }
        let mut rest = Vec::new();
        let mut current = absolute.as_path();
        while let (Some(parent), Some(name)) = (current.parent(), current.file_name()) {
            rest.push(name.to_os_string());
            current = parent;
            if let Ok(mut canonical) = std::fs::canonicalize(current) {
                for part in rest.iter().rev() {
                    match part.as_os_str() {
                        s if s == "." => {}
                        s if s == ".." => {
                            canonical.pop();
                        }
                        _ => canonical.push(part),
                    }
                }
                return canonical;
            }
        }
        absolute
    }

    /// Records `path` as read in full.
    pub fn record(&self, path: &Path) {
        self.record_seen(path, true);
    }

    /// Records `path` as read, but not in full: only some of its lines
    /// were shown, so `write` must still refuse to overwrite it.
    pub fn record_partial(&self, path: &Path) {
        self.record_seen(path, false);
    }

    fn record_seen(&self, path: &Path, whole: bool) {
        let stamp = Stamp::of(path);
        let key = Self::key(path);
        let mut seen = self.seen.lock().unwrap();
        seen.counter += 1;
        let at = seen.counter;
        // A partial read of a file that was already read whole (and has
        // not changed) does not unsee the rest.
        let whole = whole || seen.files.get(&key).is_some_and(|f| f.stamp == stamp && f.whole);
        seen.files.insert(key, SeenFile { stamp, at, whole });
    }

    /// Records `path` after `edit` changed it: the model saw the rest of it
    /// before only if it had read the whole file.
    pub fn record_edited(&self, path: &Path) {
        let stamp = Stamp::of(path);
        let key = Self::key(path);
        let mut seen = self.seen.lock().unwrap();
        seen.counter += 1;
        let at = seen.counter;
        let whole = seen.files.get(&key).is_some_and(|f| f.whole);
        seen.files.insert(key, SeenFile { stamp, at, whole });
    }

    /// The `n` files recorded most recently, most recent first, as
    /// absolute paths.
    pub fn recent(&self, n: usize) -> Vec<PathBuf> {
        let seen = self.seen.lock().unwrap();
        let mut files: Vec<(&PathBuf, u64)> = seen.files.iter().map(|(path, f)| (path, f.at)).collect();
        files.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
        files.into_iter().take(n).map(|(path, _)| path.clone()).collect()
    }

    /// Forgets every file but `keep`, e.g. once the model no longer sees
    /// the others' contents; it no longer sees subdirectories' notes either.
    pub fn retain(&self, keep: &[PathBuf]) {
        let mut seen = self.seen.lock().unwrap();
        seen.files.retain(|path, _| keep.contains(path));
        seen.notes.clear();
    }

    /// The `AGENTS.md` files of the directories between `root` (whose own
    /// is in the system prompt) and `file` that the model was not shown
    /// yet, outermost first; they count as shown from now on.
    pub fn new_notes(&self, root: &Path, file: &Path) -> Vec<PathBuf> {
        self.directory_notes(root, file, true)
    }

    fn directory_notes(&self, root: &Path, file: &Path, mark: bool) -> Vec<PathBuf> {
        let file = Self::key(file);
        let root_key = Self::key(root);
        let Ok(inside) = file.strip_prefix(&root_key) else { return Vec::new() };
        let dirs: Vec<PathBuf> =
            inside.parent().into_iter().flat_map(Path::ancestors).filter(|d| !d.as_os_str().is_empty()).map(|d| root.join(d)).collect();
        let mut seen = self.seen.lock().unwrap();
        let mut notes = Vec::new();
        for dir in dirs.into_iter().rev() {
            let note = dir.join("AGENTS.md");
            if note.is_file() && !seen.notes.contains(&note) {
                if mark { seen.notes.insert(note.clone()); }
                notes.push(note);
            }
        }
        notes
    }

    /// Waits for any other agent's or call's file change to finish; hold the
    /// guard from checking the file until recording the change.
    pub async fn changing(&self) -> tokio::sync::MutexGuard<'static, ()> {
        CHANGING.lock().await
    }

    /// Ok for a new file, or for an existing file read since it last changed.
    pub fn check_writable(&self, path: &Path) -> Result<(), String> {
        self.check_writable_with(path, false)
    }

    /// A prior stamp must always be checked, including one that went stale.
    /// Unseen directory instructions must reach the model before it edits.
    fn can_match_unseen(&self, path: &Path) -> bool {
        let key = Self::key(path);
        if self.seen.lock().unwrap().files.contains_key(&key) { return false; }
        crate::agent::may_read_for_edit(path)
            && self.directory_notes(&workdir::get(), path, false).is_empty()
    }

    /// Like [`FileTracker::check_writable`], and the whole file must have
    /// been read: `write` replaces everything, so part of it the model was
    /// not shown would be lost unseen.
    pub fn check_writable_whole(&self, path: &Path) -> Result<(), String> {
        self.check_writable_with(path, true)
    }

    fn check_writable_with(&self, path: &Path, whole: bool) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        let now = Stamp::of(path);
        match self.seen.lock().unwrap().files.get(&Self::key(path)) {
            None => Err(format!(
                "{} already exists; read it with the `read` tool before changing it",
                path.display()
            )),
            Some(seen) if seen.stamp != now => Err(format!(
                "{} changed since it was last read (another agent, a command or the user may have \
                 changed it); read it again before changing it",
                path.display()
            )),
            Some(seen) if whole && !seen.whole => Err(format!(
                "{} was only partly read; read all of it with the `read` tool before replacing it \
                 with `write` (or use `edit` for part of it)",
                path.display()
            )),
            Some(_) => Ok(()),
        }
    }
}

/// Writes `contents` to `path` through a temporary file in the same
/// directory and a rename, so the file is never seen half written. A
/// symlink is followed, and an existing file keeps its permissions.
pub(crate) async fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path).unwrap_or_else(|_| {
            std::fs::read_link(path)
                .map(|link| match link.is_absolute() {
                    true => link,
                    false => path.parent().unwrap_or(Path::new(".")).join(link),
                })
                .unwrap_or_else(|_| path.to_path_buf())
        }),
        _ => path.to_path_buf(),
    };
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = target.file_name().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name"))?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let permissions = std::fs::metadata(&target).ok().map(|m| m.permissions());
    let result = async {
        let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&temp).await?;
        file.write_all(contents).await?;
        drop(file);
        if let Some(permissions) = permissions {
            tokio::fs::set_permissions(&temp, permissions).await?;
        }
        tokio::fs::rename(&temp, &target).await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_file_has_one_key_through_dot_dot_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "v0").unwrap();
        let files = FileTracker::default();
        files.record(&file);

        assert!(files.check_writable(&sub.join("..").join("f.txt")).is_ok(), "`..` names the same file");
        assert_eq!(FileTracker::key(&file.join(".")), FileTracker::key(&file), "`.` too");
        #[cfg(unix)]
        {
            let link = dir.path().join("link.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(files.check_writable(&link).is_ok(), "a symlink names the same file");
            files.record(&link);
            assert!(files.check_writable(&file).is_ok());
        }
    }

    #[tokio::test]
    async fn atomic_write_keeps_permissions_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            write_atomic(&file, b"new").await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o755);

            let link = dir.path().join("link.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            write_atomic(&link, b"through the link").await.unwrap();
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays a link");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "through the link");
        }
        #[cfg(not(unix))]
        {
            write_atomic(&file, b"new").await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
