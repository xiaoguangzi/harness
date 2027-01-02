//! Tool abstraction and registry.
//!
//! A tool exposes a name, a description and a JSON schema to the model, and
//! executes a JSON input into a result. Adding a built-in tool means
//! implementing [`Tool`] and registering it in [`ToolRegistry::with_defaults`];
//! MCP and skill tools are registered at startup from configuration.

pub mod bash;
pub mod code;
pub mod mode;
pub mod ssh;
pub use mode::BrowserMode;
mod edit;
mod file_focus;
pub mod fork;
mod glob;
mod grep;
pub mod office;
pub mod office_author;
mod read;
pub mod shells;
pub mod snapshot;
pub use harness_workspace::scheduling;
pub(crate) use harness_workspace::spill;
pub use harness_workspace::workdir;
pub mod deepseek;
pub mod documents;
pub mod install_skill;
pub(crate) mod media;
pub mod question;
pub mod tool_search;
mod wait;
pub mod web_fetch;
mod write;

pub use bash::BashTool;
pub(crate) use bash::KillGroup;
pub use edit::EditTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use read::ReadTool;
pub(crate) use read::number_lines;
pub use shells::{BashOutputTool, KillShellTool};
#[allow(unused_imports)]
pub use wait::WaitTasksTool;
pub use write::WriteTool;

use std::collections::{BTreeMap, HashMap};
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
    /// listing a script would otherwise have to parse (`glob`'s paths). For
    /// `bash` it goes with the text: its streams and exit code apart.
    pub value: Option<Box<Value>>,
    /// What the model is told whatever a `code` script prints: a
    /// directory's instructions, or that a listing was cut short.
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
        Self {
            content: content.into(),
            is_error: false,
            images: Vec::new(),
            change: None,
            references: Vec::new(),
            value: None,
            notes: None,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::ok(content)
        }
    }

    /// With `value` for a `code` script.
    pub fn with_value(self, value: Value) -> Self {
        Self {
            value: Some(Box::new(value)),
            ..self
        }
    }

    pub fn with_change(self, change: FileChange) -> Self {
        Self {
            change: Some(Box::new(change)),
            ..self
        }
    }

    /// The `content` field of the `tool_result` block.
    pub fn to_result_content(&self) -> Value {
        if !self.references.is_empty() {
            return self
                .references
                .iter()
                .map(|name| json!({"type": "tool_reference", "tool_name": name}))
                .collect();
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
            let names: Vec<&str> = blocks
                .iter()
                .filter_map(|b| b["tool_name"].as_str())
                .collect();
            format!("Loaded {}", names.join(", "))
        }
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn full_name(&self) -> &str {
        self.name()
    }
    fn approval(&self) -> crate::extensions::mcp::Approval {
        crate::extensions::mcp::Approval::Auto
    }
    fn description(&self) -> &str;
    fn input_schema(&self) -> Value;
    /// The TypeScript type of what a `code` script gets from the tool: the
    /// text a direct call shows, unless it sets [`ToolOutput::value`].
    fn returns(&self) -> &str {
        "string"
    }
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
        if self.read_only() {
            scheduling::Access::Concurrent
        } else {
            scheduling::Access::Workspace
        }
    }
    /// The files this call writes, by resource key, for keeping same-file
    /// writes in declaration order. A file-shaped `access` is used by default;
    /// a tool with a broader access (an exclusive workspace or named resource)
    /// overrides this to name the files it changes.
    fn file_writes(&self, input: &Value) -> Vec<String> {
        match self.access(input) {
            scheduling::Access::File(key) => vec![key],
            _ => Vec::new(),
        }
    }
    /// Renames the parameters a model gave under the Claude Code tool's
    /// names (`file_path`) to this tool's own, and drops those it has no use
    /// for: models trained on Claude Code's transcripts reach for them.
    fn normalize_input(&self, _input: &mut Map<String, Value>) {}
    fn on_steer(&self) -> crate::runtime::OnSteer {
        crate::runtime::OnSteer::Finish
    }
    /// Process and script executors drain their admitted work on a direct
    /// task cancellation. Other cancellable tools can drop their wait.
    fn drains_on_cancel(&self) -> bool {
        false
    }
    /// A process handler transfers the guard with the child on handoff.
    async fn run_admitted(&self, input: Value, _guard: scheduling::Guard) -> ToolOutput {
        self.run(input).await
    }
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
    /// Shared document sessions, when the host server has a workspace.
    documents: Option<Arc<harness_workspace::documents::DocumentStore>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self {
            tools: BTreeMap::new(),
            files: None,
            multimodal: true,
            documents: None,
        }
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
        if let Some(ssh) = ssh::tool() {
            registry.register(ssh);
        }
        registry.register(BashOutputTool);
        registry.register(KillShellTool);
        registry.register(WaitTasksTool);
        registry.register(question::AskUserQuestionTool);
        registry.register(GrepTool);
        registry.register(GlobTool);
        registry.register(ReadTool::new(files.clone()));
        registry.register(EditTool::new(files.clone()));
        registry.register(WriteTool::new(files.clone()));
        registry.register(office_author::OfficeTool::new(files.clone(), true));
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
            self.register(ReadTool::new_with(files.clone(), on));
        }
        if self.get(office_author::NAME).is_some() {
            self.register(office_author::OfficeTool::with_optional_documents(
                files,
                on,
                self.documents.clone(),
            ));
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
            self.register(match &self.documents {
                Some(documents) => EditTool::new_with_documents(files.clone(), documents.clone()),
                None => EditTool::new(files.clone()),
            });
        }
        if self.get("write").is_some() {
            self.register(match &self.documents {
                Some(documents) => WriteTool::new_with_documents(files.clone(), documents.clone()),
                None => WriteTool::new(files.clone()),
            });
        }
        if self.get(office_author::NAME).is_some() {
            self.register(office_author::OfficeTool::with_optional_documents(
                files.clone(),
                self.multimodal,
                self.documents.clone(),
            ));
        }
        self.files = Some(files.clone());
        // `code` calls the file tools it was built with.
        if self.get(code::NAME).is_some() {
            self.register(code::CodeTool::new(self));
        }
    }

    /// Injects the workspace's shared `DocumentStore`: registers the seven
    /// `doc_*` agent tools and teaches `write`/`edit`/`office` to refuse paths
    /// opened in a document session. Without a store, everything stays as before.
    pub fn set_documents(&mut self, documents: Arc<harness_workspace::documents::DocumentStore>) {
        self.documents = Some(documents.clone());
        let files = self.files.clone().unwrap_or_default();
        if self.get("edit").is_some() {
            self.register(EditTool::new_with_documents(
                files.clone(),
                documents.clone(),
            ));
        }
        if self.get("write").is_some() {
            self.register(WriteTool::new_with_documents(
                files.clone(),
                documents.clone(),
            ));
        }
        if self.get(office_author::NAME).is_some() {
            self.register(office_author::OfficeTool::with_optional_documents(
                files,
                self.multimodal,
                Some(documents.clone()),
            ));
        }
        documents::register(self, documents);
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
            eprintln!(
                "warning: duplicate MCP tool `{}`; keeping the first registered tool",
                tool.name()
            );
            return;
        }
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Whether the task can change workspace files through this registry:
    /// direct writers, MCP tools, and tools that can derive writes (a
    /// subagent, a fork of the conversation, a code script over these tools).
    pub fn writes_workspace(&self) -> bool {
        self.tools.values().any(|tool| {
            !tool.read_only()
                && (matches!(
                    tool.name(),
                    "edit" | "write" | "bash" | "office" | "agent" | "fork_session" | "code"
                ) || tool.full_name().starts_with("mcp__"))
        })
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
        self.tools
            .values()
            .map(|t| definition(t.as_ref(), search && t.deferred()))
            .collect()
    }

    /// The definitions of the tools that may be deferred.
    pub fn deferrable(&self) -> Vec<ToolDef> {
        self.tools
            .values()
            .filter(|t| t.deferred())
            .map(|t| definition(t.as_ref(), true))
            .collect()
    }

    /// Makes `input` what the tool `name` takes, before hooks, permissions
    /// and the tool see the call: what [`Tool::normalize_input`] renames,
    /// and booleans and integers its schema asks for given as strings
    /// (`"true"`, `"80"`) as such.
    pub fn normalize_input(&self, name: &str, input: &mut Value) {
        let (Some(tool), Some(object)) = (self.tools.get(name), input.as_object_mut()) else {
            return;
        };
        tool.normalize_input(object);
        let needs_coercion = object.values().any(|value| {
            value
                .as_str()
                .is_some_and(|text| matches!(text, "true" | "false") || text.parse::<i64>().is_ok())
        });
        if !needs_coercion {
            return;
        }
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
        let Some(tool) = self.tools.get(name) else {
            return ToolOutput::error(format!("Unknown tool: {name}"));
        };
        let mut output = crate::runtime::dispatch(tool.as_ref(), input).await;
        if name != code::NAME && name != office_author::NAME {
            media::prepare(&mut output.images, false).await;
        }
        output
    }

    /// The file keys a call of `name` with `input` writes, for holding
    /// same-file declarations in order before hooks or scripts can reorder
    /// them.
    pub(crate) fn file_writes(&self, name: &str, input: &Value) -> Vec<String> {
        self.tools
            .get(name)
            .map(|tool| tool.file_writes(input))
            .unwrap_or_default()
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
pub fn truncate(s: &str, max: usize) -> String {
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

/// Decode typed arguments or return a tool error before doing any work.
/// Each input struct controls unknown fields with `serde(deny_unknown_fields)`.
macro_rules! parse_input {
    ($input:expr) => {
        match serde_json::from_value($input) {
            Ok(input) => input,
            Err(e) => return $crate::tools::ToolOutput::error(format!("Invalid input: {e}")),
        }
    };
}
pub(crate) use parse_input;

/// Remembers which files the model has read, and how they were at that
/// point ([`Stamp`]), so edits reject stale files and replacements require
/// a complete read.
#[derive(Clone, Default)]
pub struct FileTracker {
    /// Each file's stamp when it was recorded, and a counter value saying
    /// how recently that was.
    seen: Arc<Mutex<Seen>>,
}

fn file_lock(key: PathBuf) -> Arc<tokio::sync::Mutex<()>> {
    use std::sync::{OnceLock, Weak};
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS.get_or_init(Default::default).lock().unwrap();
    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = locks.get(&key).and_then(Weak::upgrade).unwrap_or_default();
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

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
        let contents = (meta.is_file() && meta.len() <= HASHED_BYTES)
            .then(|| std::fs::read(path).ok())
            .flatten();
        Some(Self::from_bytes(&meta, contents.as_deref()))
    }

    fn content_hash(bytes: &[u8]) -> u64 {
        use std::hash::Hasher;
        let mut hasher = std::hash::DefaultHasher::new();
        hasher.write(bytes);
        hasher.finish()
    }

    fn from_bytes(meta: &std::fs::Metadata, contents: Option<&[u8]>) -> Self {
        let hash = contents
            .filter(|_| meta.len() <= HASHED_BYTES)
            .map(Self::content_hash);
        Self::new(meta, hash)
    }

    fn new(meta: &std::fs::Metadata, hash: Option<u64>) -> Self {
        Self {
            // With a content fingerprint, touching a file doesn't invalidate a read.
            modified: if hash.is_none() {
                meta.modified().ok()
            } else {
                None
            },
            len: meta.len(),
            hash,
        }
    }
}

#[derive(Default)]
struct Seen {
    files: HashMap<PathBuf, SeenFile>,
    counter: u64,
    /// The `AGENTS.md` files of subdirectories the model was shown.
    notes: HashMap<PathBuf, (PathBuf, String)>,
}

struct SeenFile {
    stamp: Option<Stamp>,
    /// When it was recorded, larger being later.
    at: u64,
    /// Whether the model was shown all of the file, not just some lines.
    whole: bool,
    /// Inclusive, merged ranges shown for this exact version.
    pages: Vec<(usize, usize)>,
    // Recent reads and edits for compaction, independent of write permissions.
    focus: Vec<(usize, usize)>,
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

    pub(crate) fn record_excerpt(&self, path: &Path, start: usize, end: usize, total: usize) {
        self.remember(
            path,
            Stamp::of(path),
            false,
            Some((start, end.min(total), total)),
        );
    }

    fn record_seen(&self, path: &Path, whole: bool) {
        self.remember(path, Stamp::of(path), whole, None);
    }

    fn remember(
        &self,
        path: &Path,
        stamp: Option<Stamp>,
        whole: bool,
        page: Option<(usize, usize, usize)>,
    ) {
        let key = Self::key(path);
        let mut seen = self.seen.lock().unwrap();
        seen.counter += 1;
        let at = seen.counter;
        let file = seen.files.entry(key).or_insert_with(|| SeenFile {
            stamp,
            at,
            whole,
            pages: Vec::new(),
            focus: Vec::new(),
        });
        if stamp.is_none() || stamp != file.stamp {
            file.stamp = stamp;
            file.whole = false;
            file.pages.clear();
            file.focus.clear();
        }
        if let Some((start, end, _)) = page {
            file.focus.insert(0, (start, end));
            file.focus.truncate(file_focus::MAX_RANGES);
        }
        file.at = at;
        file.whole |= whole;
        if !file.whole
            && let Some((mut start, mut end, total)) = page
        {
            file.pages.retain(|&(a, b)| {
                if b + 1 < start || end + 1 < a {
                    return true;
                }
                start = start.min(a);
                end = end.max(b);
                false
            });
            file.whole = start == 1 && end == total;
            if !file.whole {
                file.pages.push((start, end));
            }
        }
        if file.whole {
            file.pages.clear();
        }
    }

    /// Use the bytes we wrote, without rereading the file or crediting a
    /// concurrent external replacement as our own.
    fn record_written(&self, path: &Path, before: &str, after: &str, whole: bool) {
        let stamp = std::fs::metadata(path)
            .ok()
            .map(|m| Stamp::from_bytes(&m, Some(after.as_bytes())));
        let ranges =
            file_focus::after_write(before, after, self.focus_ranges(path, before.as_bytes()));
        self.remember(path, stamp, whole, None);
        let key = Self::key(path);
        if let Some(file) = self.seen.lock().unwrap().files.get_mut(&key)
            && file.stamp == stamp
        {
            file.focus = ranges;
        }
    }

    pub(crate) fn focus_ranges(&self, path: &Path, bytes: &[u8]) -> Vec<(usize, usize)> {
        let key = Self::key(path);
        let seen = self.seen.lock().unwrap();
        let Some(file) = seen.files.get(&key) else {
            return Vec::new();
        };
        // A stale line number is not evidence of what was read.
        if let Some(stamp) = file.stamp
            && stamp.len == bytes.len() as u64
            && stamp.hash.is_some()
            && Some(Stamp::content_hash(bytes)) == stamp.hash
        {
            return file.focus.clone();
        }
        Vec::new()
    }

    /// The `n` files recorded most recently, most recent first, as
    /// absolute paths.
    pub fn recent(&self, n: usize) -> Vec<PathBuf> {
        let seen = self.seen.lock().unwrap();
        let mut files: Vec<(&PathBuf, u64)> =
            seen.files.iter().map(|(path, f)| (path, f.at)).collect();
        files.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
        files
            .into_iter()
            .take(n)
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Forgets every file but `keep`, e.g. once the model no longer sees
    /// the others' contents; it no longer sees subdirectories' notes either.
    pub fn retain(&self, keep: &[PathBuf]) {
        let mut seen = self.seen.lock().unwrap();
        seen.files.retain(|path, _| keep.contains(path));
        seen.notes.clear();
    }

    /// Has the notes of subdirectories shown again, once the model no longer
    /// sees them; what it read stays recorded.
    pub fn forget_notes(&self) {
        self.seen.lock().unwrap().notes.clear();
    }

    /// The instruction files of the directories between `root` (whose own
    /// is in the system prompt) and `file` that the model was not shown
    /// yet, outermost first; they count as shown from now on.
    pub fn new_notes(&self, root: &Path, file: &Path) -> Vec<PathBuf> {
        self.directory_notes(root, file, true)
    }

    fn directory_notes(&self, root: &Path, file: &Path, mark: bool) -> Vec<PathBuf> {
        let file = Self::key(file);
        let root_key = Self::key(root);
        let Ok(inside) = file.strip_prefix(&root_key) else {
            return Vec::new();
        };
        let dirs: Vec<PathBuf> = inside
            .parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .filter(|d| !d.as_os_str().is_empty())
            .map(|d| root.join(d))
            .collect();
        let mut notes = Vec::new();
        for dir in dirs.into_iter().rev() {
            let selected = crate::prompt::instructions::lazy(&dir);
            let mut seen = self.seen.lock().unwrap();
            if let Some((note, text)) = selected {
                let signature = (note.clone(), text);
                if seen.notes.get(&dir) != Some(&signature) {
                    if mark {
                        seen.notes.insert(dir, signature);
                    }
                    notes.push(note);
                }
            } else if mark {
                seen.notes.remove(&dir);
            }
        }
        notes
    }

    /// Waits for any other agent's or call's change to `path` to finish; hold
    /// the guard from checking the file until recording the change.
    pub async fn changing(&self, path: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        file_lock(Self::key(path)).lock_owned().await
    }

    /// An exact non-blank edit may verify its own precondition against the
    /// current bytes, for a top-level call or a `code` script call alike.
    /// Preserve read permissions and hooks, and require directory
    /// instructions to reach the model first. Return whether this exact
    /// version had already been read in full. `exact` is false for
    /// whitespace-only snippets, which still require a prior read.
    fn check_edit(&self, path: &Path, before: &[u8], exact: bool) -> Result<bool, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        let now = Stamp::from_bytes(&meta, Some(before));
        let key = Self::key(path);
        let stale = {
            let seen = self.seen.lock().unwrap();
            if let Some(file) = seen.files.get(&key) {
                if file.stamp == Some(now) {
                    return Ok(file.whole);
                }
                true
            } else {
                false
            }
        };
        if exact
            && crate::agent::may_read_for_edit(path)
            && self
                .directory_notes(&workdir::get(), path, false)
                .is_empty()
        {
            return Ok(false);
        }
        let reason = if stale {
            scheduling::record_conflict(Some(&key), &crate::runtime::requester());
            "changed since the last read"
        } else {
            "has not been read"
        };
        let guidance = if exact {
            "Read the affected lines with `read` before this edit (an exact edit skips that read only when no `read` permission rule or hook applies and no unread directory instructions apply)."
        } else {
            "`old_string` is whitespace-only; read the affected lines first, or include surrounding non-whitespace text so the match is unambiguous."
        };
        Err(format!("{} {reason}. {guidance}", path.display()))
    }

    /// A complete replacement must still be based on the current file.
    pub fn check_writable_whole(&self, path: &Path) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        let now = Stamp::of(path);
        match self.seen.lock().unwrap().files.get(&Self::key(path)) {
            None => Err(format!(
                "{} already exists; read it with the `read` tool before changing it",
                path.display()
            )),
            Some(seen) if now.is_none() || seen.stamp != now => {
                scheduling::record_conflict(Some(&Self::key(path)), &crate::runtime::requester());
                Err(format!(
                    "{} changed since it was last read (another agent, a command or the user may have \
                     changed it); read it again before changing it",
                    path.display()
                ))
            }
            Some(seen) if !seen.whole => Err(format!(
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
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::canonicalize(path).unwrap_or_else(|_| {
                std::fs::read_link(path)
                    .map(|link| match link.is_absolute() {
                        true => link,
                        false => path.parent().unwrap_or(Path::new(".")).join(link),
                    })
                    .unwrap_or_else(|_| path.to_path_buf())
            })
        }
        _ => path.to_path_buf(),
    };
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // Prepare through a drop-cleaned temporary file. No await between the
    // commit and the caller's synchronous checkpoint/tracker updates: a hard
    // stop cannot leave a detached rename running after its lease is dropped.
    use std::os::unix::fs::PermissionsExt;
    let permissions = std::fs::metadata(&target).ok().map(|m| m.permissions());
    let mut builder = tempfile::Builder::new();
    builder.prefix(".harness-write-");
    if permissions.is_none() {
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let (file, temp) = builder.tempfile_in(parent)?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    file.write_all(contents).await?;
    file.flush().await?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions).await?;
    }
    drop(file);
    temp.persist(target).map_err(|e| e.error)
}
