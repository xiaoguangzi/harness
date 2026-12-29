//! Document sessions: the domain layer shared by HTTP handlers and (later)
//! agent tools. Sessions live per workspace, serialize per document, and keep
//! the last disk baseline separate from the staged view.

pub mod drafts;
pub mod leases;
pub mod office;
pub mod office_ops;
pub mod oplog;
#[cfg(test)]
mod p4_tests;
pub mod zip_guard;

pub use office::{Block as OfficeBlock, Edit as OfficeEdit, TableCellRef as OfficeTableCellRef};

use crate::files::{self, Files, MAX_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub const OWNER_LEASE_TTL_MS: u64 = 30_000;
pub const OWNER_HEARTBEAT_MS: u64 = 10_000;

/// Bounded in-memory tracking for `/changes` and `diff` editor baselines.
/// Keeps the first pre-change snapshot per path (≤2 MiB each) for up to 512
/// paths and 64 MiB of baselines; paths beyond the baseline budget remain
/// tracked for `/changes` but have no `diff` baseline.
pub const MAX_EDITOR_TRACKED_PATHS: usize = 512;
pub const MAX_EDITOR_BASELINE_BYTES: usize = 64 * 1024 * 1024;
const MAX_EDITOR_FILE_BASELINE: usize = 2 * 1024 * 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DocumentFormat {
    Text,
    Docx,
    Xlsx,
    Pptx,
}

impl DocumentFormat {
    pub fn from_path(path: &str) -> Result<Self, DocError> {
        let ext = std::path::Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "docx" => Ok(Self::Docx),
            "xlsx" => Ok(Self::Xlsx),
            "pptx" => Ok(Self::Pptx),
            "docm" | "xlsm" | "pptm" | "odt" | "ods" | "odp" => Err(DocError::UnsupportedFormat(
                format!("{ext} 仅支持只读预览"),
            )),
            _ => Ok(Self::Text),
        }
    }

    pub fn is_office(self) -> bool {
        !matches!(self, Self::Text)
    }
}

/// Deterministic from workspace id and validated workspace-relative path.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct DocumentId(pub String);

impl DocumentId {
    pub fn derive(workspace_id: &str, path: &str) -> Result<Self, DocError> {
        let path = normalize_path(path)?;
        let mut hasher = Sha256::new();
        hasher.update(workspace_id.as_bytes());
        hasher.update([0]);
        hasher.update(path.as_bytes());
        let hex = format!("{:x}", hasher.finalize());
        Ok(Self(hex[..32].to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for DocumentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Paths are normalized by rejecting traversal and empty components, using the
/// same rules as every other workspace file operation.
pub fn normalize_path(path: &str) -> Result<String, DocError> {
    files::validate(path).map_err(|e| DocError::InvalidInput(e.to_string()))?;
    Ok(path.to_owned())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Actor {
    #[default]
    User,
    Agent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<String>,
    },
}

/// Worksheet locator: sheet name (via workbook.xml/rels) or 1-based worksheet file number.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SheetRef {
    Name(String),
    Index(u32),
}

/// Cell value for set_cell: JSON string, number (int/float), or boolean.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CellValue {
    String(String),
    Number(serde_json::Number),
    Bool(bool),
}

/// Underline for set_run_format: bool or OOXML underline style string.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Underline {
    Flag(bool),
    Style(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocOpKind {
    /// Whole-document replacement for Text documents.
    ReplaceText { text: String },
    /// Existing Office block edits (docx/xlsx/pptx).
    ReplaceOfficeBlocks { edits: Vec<OfficeEdit> },
    /// XLSX: set a cell to a string (inlineStr), number or boolean.
    SetCell {
        sheet: SheetRef,
        cell: String,
        value: CellValue,
    },
    /// XLSX: set a formula (with or without leading =); clears stale cached value.
    SetFormula {
        sheet: SheetRef,
        cell: String,
        formula: String,
    },
    /// DOCX: insert a paragraph after/before a stable paragraph block id.
    InsertParagraph {
        #[serde(default)]
        after_block_id: Option<String>,
        #[serde(default)]
        before_block_id: Option<String>,
        text: String,
        #[serde(default)]
        style: Option<String>,
    },
    /// DOCX: delete a paragraph (alias delete_block). Never deletes sectPr.
    #[serde(rename = "delete_paragraph", alias = "delete_block")]
    DeleteParagraph { block_id: String },
    /// DOCX: set/update pStyle on a paragraph.
    SetParagraphStyle { block_id: String, style: String },
    /// DOCX: apply basic run formatting (b/i/u/color) to text runs in a paragraph.
    SetRunFormat {
        block_id: String,
        #[serde(default)]
        bold: Option<bool>,
        #[serde(default)]
        italic: Option<bool>,
        #[serde(default)]
        underline: Option<Underline>,
        #[serde(default)]
        color: Option<String>,
    },
    /// DOCX: replace a table cell's text (0-based table/row/col).
    SetTableCell {
        table: usize,
        row: usize,
        col: usize,
        text: String,
    },
    /// PPTX: replace a shape's text (slide = 1-based slide number; shape name or id).
    SetShapeText {
        slide: u32,
        #[serde(default)]
        shape: Option<String>,
        #[serde(default)]
        shape_id: Option<u32>,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocOp {
    pub op_id: String,
    pub base_revision: String,
    #[serde(default)]
    pub actor: Actor,
    /// Unix milliseconds when the op was staged (0 = filled by the store).
    #[serde(default)]
    pub timestamp: u64,
    #[serde(flatten)]
    pub kind: DocOpKind,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnerLease {
    pub client_id: String,
    pub expires_at: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SaveState {
    Clean,
    Dirty,
    Saving,
    Conflict,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConflictInfo {
    pub doc_id: String,
    pub path: String,
    pub base_revision: String,
    pub disk_revision: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DocumentSnapshot {
    pub doc_id: String,
    pub workspace_id: String,
    pub path: String,
    pub format: DocumentFormat,
    pub disk_revision: String,
    pub view_revision: String,
    pub dirty: bool,
    pub save_state: SaveState,
    pub staged_ops: Vec<DocOp>,
    pub owner: Option<OwnerLease>,
    pub conflict: Option<ConflictInfo>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<OfficeBlock>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_copy: Option<String>,
    #[serde(default)]
    pub size: usize,
}

#[derive(Debug)]
pub enum DocError {
    InvalidInput(String),
    NotFound(String),
    UnsupportedFormat(String),
    Unsupported(String),
    ReadOnly(String),
    TooLarge(String),
    Conflict(ConflictInfo),
    RevisionMismatch {
        doc_id: String,
        expected: String,
        actual: String,
    },
    LeaseConflict {
        doc_id: String,
        owner: OwnerLease,
    },
    UnsavedChanges {
        doc_id: String,
        path: String,
    },
    AlreadyExists {
        path: String,
    },
    Internal(String),
}

impl DocError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "invalid_input",
            Self::NotFound(_) => "not_found",
            Self::UnsupportedFormat(_) => "unsupported_format",
            Self::Unsupported(_) => "unsupported",
            Self::ReadOnly(_) => "read_only",
            Self::TooLarge(_) => "too_large",
            Self::Conflict(_) => "conflict",
            Self::RevisionMismatch { .. } => "revision_mismatch",
            Self::LeaseConflict { .. } => "lease_conflict",
            Self::UnsavedChanges { .. } => "unsaved_changes",
            Self::AlreadyExists { .. } => "exists",
            Self::Internal(_) => "internal",
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::InvalidInput(_)
            | Self::UnsupportedFormat(_)
            | Self::Unsupported(_)
            | Self::ReadOnly(_) => 400,
            Self::TooLarge(_) => 413,
            Self::NotFound(_) => 404,
            Self::Conflict(_)
            | Self::RevisionMismatch { .. }
            | Self::LeaseConflict { .. }
            | Self::UnsavedChanges { .. }
            | Self::AlreadyExists { .. } => 409,
            Self::Internal(_) => 500,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::InvalidInput(m)
            | Self::NotFound(m)
            | Self::UnsupportedFormat(m)
            | Self::Unsupported(m)
            | Self::ReadOnly(m)
            | Self::TooLarge(m)
            | Self::Internal(m) => m.clone(),
            Self::Conflict(_) => "磁盘文件已更新，请重新加载后再保存".into(),
            Self::RevisionMismatch { .. } => "编辑所基于的版本已变化，请重新加载文档".into(),
            Self::LeaseConflict { .. } => "文档正由另一个窗口编辑".into(),
            Self::UnsavedChanges { .. } => "文档有未保存的修改，请先保存或放弃".into(),
            Self::AlreadyExists { path } => format!("目标文件已存在: {path}"),
        }
    }

    pub fn body(&self) -> serde_json::Value {
        let mut body = serde_json::json!({"error": self.message(), "code": self.code()});
        match self {
            Self::Conflict(info) => {
                body["doc_id"] = serde_json::json!(info.doc_id);
                body["path"] = serde_json::json!(info.path);
                body["base_revision"] = serde_json::json!(info.base_revision);
                body["disk_revision"] = serde_json::json!(info.disk_revision);
            }
            Self::RevisionMismatch { doc_id, expected, actual } => {
                body["doc_id"] = serde_json::json!(doc_id);
                body["base_revision"] = serde_json::json!(actual);
                body["view_revision"] = serde_json::json!(expected);
            }
            Self::LeaseConflict { doc_id, owner } => {
                body["doc_id"] = serde_json::json!(doc_id);
                body["owner"] = serde_json::json!(owner);
            }
            Self::UnsavedChanges { doc_id, path } => {
                body["doc_id"] = serde_json::json!(doc_id);
                body["path"] = serde_json::json!(path);
            }
            Self::AlreadyExists { path } => {
                body["path"] = serde_json::json!(path);
            }
            _ => {}
        }
        body
    }
}

impl std::fmt::Display for DocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for DocError {}

fn map_read_error(error: &anyhow::Error, path: &str) -> DocError {
    if files::is_missing(error) {
        DocError::NotFound(format!("文件不存在: {path}"))
    } else {
        DocError::InvalidInput(error.to_string())
    }
}

fn validate_bytes(format: DocumentFormat, path: &str, bytes: &[u8]) -> Result<(), DocError> {
    if bytes.len() > MAX_BYTES {
        return Err(DocError::TooLarge("文件不能超过 32 MiB".into()));
    }
    match format {
        DocumentFormat::Text => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| DocError::InvalidInput("文本文件不是有效的 UTF-8".into()))?;
            if text.contains('\0') {
                return Err(DocError::InvalidInput("仅支持文本文件".into()));
            }
        }
        _ => {
            office::process(bytes, path, &[]).map_err(|e| DocError::InvalidInput(e.to_string()))?;
        }
    }
    Ok(())
}

fn validate_view_for_write(session: &DocumentSession) -> Result<(), DocError> {
    if session.view.len() > MAX_BYTES {
        return Err(DocError::TooLarge("文件不能超过 32 MiB".into()));
    }
    if session.format.is_office() {
        zip_guard::validate_zip(&session.view)
            .map_err(|e| DocError::InvalidInput(e.to_string()))?;
    }
    Ok(())
}

fn apply_kind(
    format: DocumentFormat,
    path: &str,
    view: Vec<u8>,
    kind: &DocOpKind,
) -> Result<Vec<u8>, DocError> {
    match kind {
        DocOpKind::ReplaceText { text } => {
            if format.is_office() {
                return Err(DocError::InvalidInput(
                    "replace_text 仅适用于文本文件".into(),
                ));
            }
            if text.len() > MAX_BYTES {
                return Err(DocError::TooLarge("文件不能超过 32 MiB".into()));
            }
            if text.contains('\0') {
                return Err(DocError::InvalidInput("文本不能包含 NUL 字符".into()));
            }
            Ok(text.as_bytes().to_vec())
        }
        DocOpKind::ReplaceOfficeBlocks { edits } => {
            if !format.is_office() {
                return Err(DocError::InvalidInput(
                    "replace_office_blocks 仅适用于 Office 文件".into(),
                ));
            }
            if edits.is_empty() {
                return Err(DocError::InvalidInput("需要至少一项编辑".into()));
            }
            let (next, _) = office::process(&view, path, edits).map_err(|e| {
                let message = e.to_string();
                if message.contains("read-only") {
                    DocError::ReadOnly(message)
                } else {
                    DocError::InvalidInput(message)
                }
            })?;
            Ok(next)
        }
        kind => {
            if !format.is_office() {
                return Err(DocError::InvalidInput(
                    "Office 语义操作仅适用于 Office 文件".into(),
                ));
            }
            office_ops::apply_op(&view, format, kind)
        }
    }
}

/// Event emitted for SSE listeners; carries no transport types.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DocumentNotice {
    pub kind: String,
    pub doc_id: String,
    pub path: String,
    pub view_revision: String,
    pub disk_revision: String,
    pub origin: String,
}

pub type DocumentNotifier = Arc<dyn Fn(DocumentNotice) + Send + Sync>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DraftSummary {
    pub doc_id: String,
    pub path: String,
    pub format: DocumentFormat,
    pub base_revision: String,
    pub view_revision: String,
    pub updated_at: u64,
    pub staged_ops: usize,
    pub disk_revision: String,
    pub disk_changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseAction {
    Acquire,
    Renew,
    Release,
    Takeover,
}

pub struct DocumentSession {
    pub doc_id: String,
    pub workspace_id: String,
    pub path: String,
    pub format: DocumentFormat,
    pub disk_revision: String,
    pub view_revision: String,
    pub dirty: bool,
    pub staged_ops: Vec<DocOp>,
    pub owner: Option<OwnerLease>,
    pub save_state: SaveState,
    pub conflict: Option<ConflictInfo>,
    view: Vec<u8>,
    base: Vec<u8>,
    /// Op ids already applied or committed in this session (idempotent replay).
    seen_ops: HashSet<String>,
}

impl DocumentSession {
    fn new(
        workspace_id: String,
        doc_id: String,
        path: String,
        bytes: Vec<u8>,
    ) -> Result<Self, DocError> {
        let format = DocumentFormat::from_path(&path)?;
        validate_bytes(format, &path, &bytes)?;
        let revision = files::digest(&bytes);
        Ok(Self {
            workspace_id,
            doc_id,
            path,
            format,
            disk_revision: revision.clone(),
            view_revision: revision,
            dirty: false,
            staged_ops: Vec::new(),
            owner: None,
            save_state: SaveState::Clean,
            conflict: None,
            view: bytes.clone(),
            base: bytes,
            seen_ops: HashSet::new(),
        })
    }

    fn prune_owner(&mut self, now: u64) {
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.expires_at <= now)
        {
            self.owner = None;
        }
    }

    fn release_owner(&mut self, client_id: &str) {
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.client_id == client_id)
        {
            self.owner = None;
        }
    }

    fn reset_from_disk(&mut self, bytes: Vec<u8>) -> Result<(), DocError> {
        validate_bytes(self.format, &self.path, &bytes)?;
        let revision = files::digest(&bytes);
        self.disk_revision = revision.clone();
        self.view_revision = revision;
        self.view = bytes.clone();
        self.base = bytes;
        self.dirty = false;
        self.staged_ops.clear();
        self.seen_ops.clear();
        self.conflict = None;
        self.save_state = SaveState::Clean;
        Ok(())
    }

    fn snapshot(&self, client_id: Option<&str>, now: u64) -> DocumentSnapshot {
        let owner = self
            .owner
            .clone()
            .filter(|owner| owner.expires_at > now);
        let read_only = matches!((client_id, &owner), (Some(client), Some(owner)) if owner.client_id != client);
        let text = match self.format {
            DocumentFormat::Text => std::str::from_utf8(&self.view).ok().map(str::to_owned),
            _ => None,
        };
        let blocks = match self.format {
            DocumentFormat::Text => None,
            _ => office::process(&self.view, &self.path, &[])
                .ok()
                .map(|(_, blocks)| blocks),
        };
        DocumentSnapshot {
            doc_id: self.doc_id.clone(),
            workspace_id: self.workspace_id.clone(),
            path: self.path.clone(),
            format: self.format,
            disk_revision: self.disk_revision.clone(),
            view_revision: self.view_revision.clone(),
            dirty: self.dirty,
            save_state: self.save_state,
            staged_ops: self.staged_ops.clone(),
            owner,
            conflict: self.conflict.clone(),
            read_only,
            text,
            blocks,
            conflict_copy: None,
            size: self.view.len(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveAction {
    Reload,
    Overwrite,
    SaveAs(String),
}

struct SessionInner {
    session: Mutex<DocumentSession>,
    save: Mutex<()>,
}

type SessionHandle = Arc<SessionInner>;

#[derive(Default)]
struct EditorEdits {
    entries: BTreeMap<String, Option<Vec<u8>>>,
    baseline_bytes: usize,
}

pub struct DocumentStore {
    workspace_id: String,
    files: Arc<Files>,
    sessions: Mutex<HashMap<String, SessionHandle>>,
    /// First disk baseline per path changed through any save path, for
    /// `/changes` and `diff` (replaces the old 50-file-only `ws.edits` map).
    edits: Mutex<EditorEdits>,
    drafts: Option<drafts::DraftStore>,
    oplog: Option<oplog::OpLogStore>,
    leases: Option<leases::LeaseStore>,
    notifier: Option<DocumentNotifier>,
    #[cfg(test)]
    save_write_hook: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
}

impl DocumentStore {
    pub fn new(files: Arc<Files>) -> Self {
        Self {
            workspace_id: files.id.clone(),
            files,
            sessions: Mutex::new(HashMap::new()),
            edits: Mutex::new(EditorEdits::default()),
            drafts: None,
            oplog: None,
            leases: None,
            notifier: None,
            #[cfg(test)]
            save_write_hook: Mutex::new(None),
        }
    }

    /// Enable recovery draft persistence under the given workspace draft directory.
    pub fn with_drafts(mut self, root: PathBuf) -> Self {
        let store = drafts::DraftStore::new(root);
        let _ = store.prune();
        self.drafts = Some(store);
        self
    }

    /// Enable persistent op history under the given workspace op-log directory.
    pub fn with_oplog(mut self, root: PathBuf) -> Self {
        let store = oplog::OpLogStore::new(root);
        let _ = store.prune();
        self.oplog = Some(store);
        self
    }

    /// Enable cross-process lease files under the given workspace lease directory.
    pub fn with_leases(mut self, root: PathBuf) -> Self {
        self.leases = Some(leases::LeaseStore::new(root));
        self
    }

    pub fn with_notifier(mut self, notifier: DocumentNotifier) -> Self {
        self.notifier = Some(notifier);
        self
    }

    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    /// Workspace-relative path of `path` (absolute inside the workspace or
    /// already relative), validated by the same rules as other file APIs.
    pub fn relative(&self, path: &std::path::Path) -> Option<String> {
        if let Some(relative) = self.files.relative(path) {
            return Some(relative);
        }
        if path.is_absolute() {
            if let Ok(canonical) = std::fs::canonicalize(path)
                && let Some(relative) = self.files.relative(&canonical)
            {
                return Some(relative);
            }
            if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
                && let Ok(parent) = std::fs::canonicalize(parent)
            {
                return self.files.relative(&parent.join(name));
            }
        }
        None
    }

    /// Absolute filesystem path of a validated workspace-relative path.
    pub fn absolute(&self, path: &str) -> PathBuf {
        self.files.path.join(path)
    }

    /// Whether `path` currently has an open document session, regardless of
    /// whether it is dirty or owned by a UI lease.
    pub fn is_open_path(&self, path: &std::path::Path) -> bool {
        let Some(relative) = self.relative(path) else {
            return false;
        };
        let Ok(doc_id) = DocumentId::derive(&self.workspace_id, &relative) else {
            return false;
        };
        self.sessions
            .lock()
            .map(|map| map.contains_key(doc_id.as_str()))
            .unwrap_or(false)
    }

    /// Refuses direct tool writes to a path that is open in a document
    /// session: the agent must go through `doc_*` tools instead.
    pub fn check_direct_write(&self, path: &std::path::Path) -> Result<(), String> {
        let Some(relative) = self.relative(path) else {
            return Ok(());
        };
        let Ok(doc_id) = DocumentId::derive(&self.workspace_id, &relative) else {
            return Ok(());
        };
        let open = self
            .sessions
            .lock()
            .map(|map| map.contains_key(doc_id.as_str()))
            .unwrap_or(false);
        if open {
            return Err(format!(
                "{relative} is open in a document session (doc_id: {doc_id}); use `doc_read` / `doc_apply` / `doc_save` / `doc_save_as` / `doc_reload` instead, or ask the user to close the document before writing it directly"
            ));
        }
        Ok(())
    }

    /// Records the pre-change disk bytes for `/changes` and `diff` compatibility.
    /// `prior = None` still marks the path as editor-changed (e.g. oversized or
    /// newly created files).
    pub fn record_editor_change(&self, path: &str, prior: Option<Vec<u8>>) {
        let mut prior = prior.filter(|bytes| bytes.len() <= MAX_EDITOR_FILE_BASELINE);
        let Ok(mut edits) = self.edits.lock() else { return };
        if edits.entries.contains_key(path) {
            return;
        }
        if edits.entries.len() >= MAX_EDITOR_TRACKED_PATHS {
            // Evict the lexicographically first path (bounded, deterministic).
            if let Some(oldest) = edits.entries.keys().next().cloned() {
                if let Some(Some(bytes)) = edits.entries.remove(&oldest) {
                    edits.baseline_bytes = edits.baseline_bytes.saturating_sub(bytes.len());
                }
            }
        }
        if let Some(bytes) = &prior {
            if edits.baseline_bytes.saturating_add(bytes.len()) > MAX_EDITOR_BASELINE_BYTES {
                // Still track the path for `/changes`; only the diff baseline
                // degrades under the total baseline budget.
                prior = None;
            } else {
                edits.baseline_bytes += bytes.len();
            }
        }
        edits.entries.insert(path.to_owned(), prior);
    }

    pub fn editor_changes(&self) -> Vec<String> {
        self.edits
            .lock()
            .map(|edits| edits.entries.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn editor_original(&self, path: &str) -> Option<Vec<u8>> {
        self.edits
            .lock()
            .ok()
            .and_then(|edits| edits.entries.get(path).cloned().flatten())
    }

    fn drop_oplog(&self, doc_id: &str) {
        if let Some(store) = &self.oplog {
            let _ = store.remove(doc_id);
        }
    }

    fn persist_ops(&self, doc_id: &str, path: &str, ops: &[DocOp]) {
        let Some(store) = &self.oplog else { return };
        if ops.is_empty() {
            return;
        }
        let records: Vec<oplog::OpRecord> = ops
            .iter()
            .map(|op| oplog::OpRecord::from_op(op, false))
            .collect();
        let _ = store.append(doc_id, path, &records);
    }

    fn mark_ops_saved(&self, doc_id: &str, ops: &[DocOp]) {
        let Some(store) = &self.oplog else { return };
        let ids: Vec<String> = ops.iter().map(|op| op.op_id.clone()).collect();
        let _ = store.mark_saved(doc_id, &ids);
    }

    fn seen_op_ids(&self, doc_id: &str) -> HashSet<String> {
        self.oplog
            .as_ref()
            .map(|store| store.seen_ids(doc_id))
            .unwrap_or_default()
    }

    fn drop_unsaved_ops(&self, doc_id: &str) -> HashSet<String> {
        let Some(store) = &self.oplog else {
            return HashSet::new();
        };
        store.drop_unsaved(doc_id).unwrap_or_default()
    }

    /// Effective owner lease: file-backed when configured, otherwise in-memory.
    fn active_owner(&self, session: &DocumentSession, now: u64) -> Option<OwnerLease> {
        if let Some(store) = &self.leases {
            store.read(&session.doc_id, now)
        } else {
            session
                .owner
                .clone()
                .filter(|owner| owner.expires_at > now)
        }
    }

    fn refresh_owner(&self, session: &mut DocumentSession, now: u64) {
        if self.leases.is_some() {
            session.owner = self.active_owner(session, now);
        } else {
            session.prune_owner(now);
        }
    }

    /// Validates ownership (without mutating the session) and returns the lease
    /// that should be stored on commit. A client without an active lease claims
    /// one; a conflicting active lease returns LeaseConflict.
    fn check_owner(
        &self,
        session: &DocumentSession,
        client_id: Option<&str>,
        now: u64,
    ) -> Result<Option<OwnerLease>, DocError> {
        let current = self.active_owner(session, now);
        let Some(client) = client_id else {
            return Ok(current);
        };
        match current {
            Some(mut owner) if owner.client_id == client => {
                owner.expires_at = now + OWNER_LEASE_TTL_MS;
                Ok(Some(owner))
            }
            Some(owner) => Err(DocError::LeaseConflict {
                doc_id: session.doc_id.clone(),
                owner,
            }),
            None => Ok(Some(OwnerLease {
                client_id: client.to_owned(),
                expires_at: now + OWNER_LEASE_TTL_MS,
            })),
        }
    }

    fn commit_owner(
        &self,
        session: &mut DocumentSession,
        lease: Option<OwnerLease>,
        persist: bool,
    ) {
        session.owner = lease.clone();
        if persist {
            if let (Some(store), Some(lease)) = (&self.leases, lease) {
                let _ = store.write(&session.doc_id, &lease);
            }
        }
    }

    fn ensure_owner(
        &self,
        session: &mut DocumentSession,
        client_id: Option<&str>,
        now: u64,
    ) -> Result<(), DocError> {
        let lease = self.check_owner(session, client_id, now)?;
        self.commit_owner(session, lease, client_id.is_some());
        Ok(())
    }

    fn acquire_owner_best_effort(
        &self,
        session: &mut DocumentSession,
        client_id: Option<&str>,
        now: u64,
    ) {
        let current = self.active_owner(session, now);
        match (client_id, current) {
            (Some(client), Some(owner)) if owner.client_id == client => {
                let renewed = OwnerLease {
                    client_id: client.to_owned(),
                    expires_at: now + OWNER_LEASE_TTL_MS,
                };
                self.commit_owner(session, Some(renewed), true);
            }
            (Some(_client), Some(owner)) => {
                // Another client owns it: mirror the lease so snapshots report
                // read_only, but never steal it.
                self.commit_owner(session, Some(owner), false);
            }
            (Some(client), None) => {
                let lease = OwnerLease {
                    client_id: client.to_owned(),
                    expires_at: now + OWNER_LEASE_TTL_MS,
                };
                self.commit_owner(session, Some(lease), true);
            }
            (None, owner) => self.commit_owner(session, owner, false),
        }
    }

    fn release_owner_lease(&self, session: &mut DocumentSession, client_id: &str) {
        session.release_owner(client_id);
        if let Some(store) = &self.leases {
            if store
                .read_raw(&session.doc_id)
                .is_some_and(|owner| owner.client_id == client_id)
            {
                let _ = store.remove(&session.doc_id);
            }
        }
    }

    fn remove_lease_file(&self, doc_id: &str) {
        if let Some(store) = &self.leases {
            let _ = store.remove(doc_id);
        }
    }

    fn new_handle(session: DocumentSession) -> SessionHandle {
        Arc::new(SessionInner {
            session: Mutex::new(session),
            save: Mutex::new(()),
        })
    }

    fn notify(&self, kind: &str, session: &DocumentSession, origin: &str) {
        let Some(notifier) = &self.notifier else { return };
        notifier(DocumentNotice {
            kind: kind.to_owned(),
            doc_id: session.doc_id.clone(),
            path: session.path.clone(),
            view_revision: session.view_revision.clone(),
            disk_revision: if kind == "document_conflict" {
                session
                    .conflict
                    .as_ref()
                    .map(|conflict| conflict.disk_revision.clone())
                    .unwrap_or_else(|| session.disk_revision.clone())
            } else {
                session.disk_revision.clone()
            },
            origin: origin.to_owned(),
        });
    }

    fn sync_draft(&self, session: &DocumentSession) {
        let Some(store) = &self.drafts else { return };
        if session.dirty && !session.staged_ops.is_empty() {
            let draft = drafts::Draft {
                doc_id: session.doc_id.clone(),
                path: session.path.clone(),
                format: session.format,
                base_revision: session.disk_revision.clone(),
                view_revision: session.view_revision.clone(),
                updated_at: now_ms(),
                ops: session.staged_ops.clone(),
                base: session.base.clone(),
            };
            let _ = store.save(&draft);
        } else {
            let _ = store.remove(&session.doc_id);
        }
    }

    fn drop_draft(&self, doc_id: &str) {
        if let Some(store) = &self.drafts {
            let _ = store.remove(doc_id);
        }
    }

    pub fn list(&self, client_id: Option<&str>) -> Vec<DocumentSnapshot> {
        let handles: Vec<SessionHandle> = match self.sessions.lock() {
            Ok(map) => map.values().cloned().collect(),
            Err(_) => return Vec::new(),
        };
        let now = now_ms();
        handles
            .into_iter()
            .filter_map(|handle| {
                handle.session.lock().ok().map(|mut session| {
                    self.refresh_owner(&mut session, now);
                    session.snapshot(client_id, now)
                })
            })
            .collect()
    }

    pub fn drafts(&self) -> Vec<DraftSummary> {
        let Some(store) = &self.drafts else {
            return Vec::new();
        };
        let open: HashSet<String> = match self.sessions.lock() {
            Ok(map) => map.keys().cloned().collect(),
            Err(_) => HashSet::new(),
        };
        store
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|info| !open.contains(&info.doc_id))
            .map(|info| {
                let disk_revision = self
                    .files
                    .read(&info.path, MAX_BYTES)
                    .map(|bytes| files::digest(&bytes))
                    .unwrap_or_default();
                let disk_changed = disk_revision != info.base_revision;
                DraftSummary {
                    doc_id: info.doc_id,
                    path: info.path,
                    format: info.format,
                    base_revision: info.base_revision,
                    view_revision: info.view_revision,
                    updated_at: info.updated_at,
                    staged_ops: info.staged_ops,
                    disk_revision,
                    disk_changed,
                }
            })
            .collect()
    }

    pub fn remove_draft(&self, doc_id: &str) -> Result<bool, DocError> {
        let Some(store) = &self.drafts else {
            return Ok(false);
        };
        let exists = store
            .load(doc_id)
            .map_err(|e| DocError::InvalidInput(format!("草稿损坏: {e}")))?
            .is_some();
        store
            .remove(doc_id)
            .map_err(|e| DocError::Internal(e.to_string()))?;
        self.drop_oplog(doc_id);
        Ok(exists)
    }

    pub fn restore_draft(
        &self,
        doc_id: &str,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let store = self
            .drafts
            .as_ref()
            .ok_or_else(|| DocError::NotFound("没有可恢复的草稿".into()))?;
        let draft = store
            .load(doc_id)
            .map_err(|e| DocError::InvalidInput(format!("草稿损坏: {e}")))?
            .ok_or_else(|| DocError::NotFound("草稿不存在".into()))?;
        let format = DocumentFormat::from_path(&draft.path)?;
        if format != draft.format {
            return Err(DocError::InvalidInput("草稿格式不匹配".into()));
        }
        let derived = DocumentId::derive(&self.workspace_id, &draft.path)?;
        if derived.as_str() != doc_id {
            return Err(DocError::NotFound("草稿不属于当前工作区".into()));
        }
        validate_bytes(format, &draft.path, &draft.base)?;
        if files::digest(&draft.base) != draft.base_revision {
            return Err(DocError::InvalidInput("草稿基线校验失败".into()));
        }
        let mut view = draft.base.clone();
        for op in &draft.ops {
            view = apply_kind(format, &draft.path, view, &op.kind)?;
        }
        validate_bytes(format, &draft.path, &view)?;
        let view_revision = files::digest(&view);
        let disk_current = match self.files.read(&draft.path, MAX_BYTES) {
            Ok(bytes) => files::digest(&bytes),
            Err(error) if files::is_missing(&error) => String::new(),
            Err(error) => return Err(map_read_error(&error, &draft.path)),
        };
        let conflict = if disk_current != draft.base_revision {
            Some(ConflictInfo {
                doc_id: doc_id.to_owned(),
                path: draft.path.clone(),
                base_revision: draft.base_revision.clone(),
                disk_revision: disk_current,
            })
        } else {
            None
        };
        let mut seen_ops = self.seen_op_ids(doc_id);
        seen_ops.extend(draft.ops.iter().map(|op| op.op_id.clone()));
        let restored = DocumentSession {
            workspace_id: self.workspace_id.clone(),
            doc_id: doc_id.to_owned(),
            path: draft.path.clone(),
            format,
            disk_revision: draft.base_revision.clone(),
            view_revision,
            dirty: !draft.ops.is_empty(),
            staged_ops: draft.ops.clone(),
            owner: None,
            save_state: if conflict.is_some() {
                SaveState::Conflict
            } else {
                SaveState::Dirty
            },
            conflict,
            view,
            base: draft.base.clone(),
            seen_ops,
        };
        let existing = self
            .sessions
            .lock()
            .map_err(|_| DocError::Internal("文档会话表锁已损坏".into()))?
            .get(doc_id)
            .cloned();
        let handle = if let Some(handle) = existing {
            {
                let mut session = Self::lock_session(&handle)?;
                if session.dirty {
                    return Err(DocError::InvalidInput("该文档已有未保存的修改".into()));
                }
                *session = restored;
            }
            handle
        } else {
            let handle = Self::new_handle(restored);
            self.sessions
                .lock()
                .map_err(|_| DocError::Internal("文档会话表锁已损坏".into()))?
                .insert(doc_id.to_owned(), handle.clone());
            handle
        };
        self.persist_ops(doc_id, &draft.path, &draft.ops);
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.acquire_owner_best_effort(&mut session, client_id, now);
        Ok(session.snapshot(client_id, now))
    }

    fn handle(&self, doc_id: &str) -> Result<SessionHandle, DocError> {
        self.sessions
            .lock()
            .map_err(|_| DocError::Internal("文档会话表锁已损坏".into()))?
            .get(doc_id)
            .cloned()
            .ok_or_else(|| DocError::NotFound(format!("文档会话不存在: {doc_id}")))
    }

    fn lock_session(handle: &SessionHandle) -> Result<MutexGuard<'_, DocumentSession>, DocError> {
        handle
            .session
            .lock()
            .map_err(|_| DocError::Internal("文档会话锁已损坏".into()))
    }

    pub fn path_of(&self, doc_id: &str) -> Result<String, DocError> {
        let handle = self.handle(doc_id)?;
        let session = Self::lock_session(&handle)?;
        Ok(session.path.clone())
    }

    /// Read-only snapshot of an open session's current view (no disk sync).
    pub fn snapshot(&self, doc_id: &str, client_id: Option<&str>) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.refresh_owner(&mut session, now);
        Ok(session.snapshot(client_id, now))
    }

    /// Closes a clean document session; dirty sessions must be saved or
    /// discarded first. Closing lets direct `write`/`edit`/`office` tools
    /// touch the path again.
    pub fn close(&self, doc_id: &str) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let snapshot = {
            let mut session = Self::lock_session(&handle)?;
            if session.dirty {
                return Err(DocError::UnsavedChanges {
                    doc_id: session.doc_id.clone(),
                    path: session.path.clone(),
                });
            }
            let now = now_ms();
            self.refresh_owner(&mut session, now);
            session.snapshot(None, now)
        };
        if let Ok(mut map) = self.sessions.lock() {
            map.remove(doc_id);
        }
        self.drop_draft(doc_id);
        Ok(snapshot)
    }

    pub fn open(&self, path: &str, client_id: Option<&str>) -> Result<DocumentSnapshot, DocError> {
        let path = normalize_path(path)?;
        let doc_id = DocumentId::derive(&self.workspace_id, &path)?;
        let existing = self
            .sessions
            .lock()
            .map_err(|_| DocError::Internal("文档会话表锁已损坏".into()))?
            .get(doc_id.as_str())
            .cloned();
        if let Some(handle) = existing {
            let mut session = Self::lock_session(&handle)?;
            if !session.dirty {
                match self.files.read(&path, MAX_BYTES) {
                    Ok(bytes) => {
                        session.reset_from_disk(bytes)?;
                        session.seen_ops = self.seen_op_ids(doc_id.as_str());
                    }
                    Err(error) if files::is_missing(&error) => {
                        drop(session);
                        if let Ok(mut map) = self.sessions.lock() {
                            map.remove(doc_id.as_str());
                        }
                        return Err(DocError::NotFound(format!("文件不存在: {path}")));
                    }
                    Err(error) => return Err(map_read_error(&error, &path)),
                }
            }
            let now = now_ms();
            self.acquire_owner_best_effort(&mut session, client_id, now);
            return Ok(session.snapshot(client_id, now));
        }
        let bytes = self
            .files
            .read(&path, MAX_BYTES)
            .map_err(|e| map_read_error(&e, &path))?;
        let mut session = DocumentSession::new(
            self.workspace_id.clone(),
            doc_id.as_str().to_owned(),
            path.clone(),
            bytes,
        )?;
        session.seen_ops = self.seen_op_ids(doc_id.as_str());
        let handle = Self::new_handle(session);
        {
            let mut map = self
                .sessions
                .lock()
                .map_err(|_| DocError::Internal("文档会话表锁已损坏".into()))?;
            if let Some(existing) = map.get(doc_id.as_str()).cloned() {
                drop(map);
                let mut session = Self::lock_session(&existing)?;
                let now = now_ms();
                self.acquire_owner_best_effort(&mut session, client_id, now);
                return Ok(session.snapshot(client_id, now));
            }
            map.insert(doc_id.as_str().to_owned(), handle.clone());
        }
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.acquire_owner_best_effort(&mut session, client_id, now);
        Ok(session.snapshot(client_id, now))
    }

    /// Stages a batch of ops as a single transaction: every op is validated
    /// and applied against local copies first; any failure leaves the session,
    /// draft and op log completely unchanged. Duplicate op_ids already seen
    /// (staged or persisted from previous saves/restarts) are skipped as
    /// idempotent replays, even when their base_revision is stale. An empty
    /// base_revision means "chain from the previous op in this batch" (used by
    /// the agent doc_apply tool when per-op base_revision is omitted).
    pub fn apply(
        &self,
        doc_id: &str,
        ops: Vec<DocOp>,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        let lease = self.check_owner(&session, client_id, now)?;
        let mut view = session.view.clone();
        let mut view_revision = session.view_revision.clone();
        let mut staged = session.staged_ops.clone();
        let mut seen_ops = session.seen_ops.clone();
        let mut new_ops = Vec::new();
        for mut op in ops {
            if op.op_id.trim().is_empty() {
                return Err(DocError::InvalidInput("op_id 不能为空".into()));
            }
            if seen_ops.contains(&op.op_id)
                || staged.iter().any(|existing| existing.op_id == op.op_id)
            {
                continue;
            }
            if op.base_revision.is_empty() {
                op.base_revision = view_revision.clone();
            }
            if op.base_revision != view_revision {
                return Err(DocError::RevisionMismatch {
                    doc_id: session.doc_id.clone(),
                    expected: view_revision,
                    actual: op.base_revision,
                });
            }
            if op.timestamp == 0 {
                op.timestamp = now;
            }
            // Validation + transformation on local copies only.
            view = apply_kind(session.format, &session.path, view, &op.kind)?;
            view_revision = files::digest(&view);
            seen_ops.insert(op.op_id.clone());
            new_ops.push(op.clone());
            staged.push(op);
        }
        // Commit point: no fallible work below this line.
        self.commit_owner(&mut session, lease, client_id.is_some());
        if !new_ops.is_empty() || !session.dirty {
            session.view = view;
            session.view_revision = view_revision;
            session.staged_ops = staged;
            session.seen_ops = seen_ops;
            if !session.staged_ops.is_empty() {
                session.dirty = true;
            }
            session.save_state = if session.conflict.is_some() {
                SaveState::Conflict
            } else if session.dirty {
                SaveState::Dirty
            } else {
                SaveState::Clean
            };
            self.sync_draft(&session);
            if !new_ops.is_empty() {
                self.persist_ops(&session.doc_id, &session.path, &new_ops);
            }
        }
        Ok(session.snapshot(client_id, now))
    }

    pub fn save(
        &self,
        doc_id: &str,
        client_id: Option<&str>,
        expected_view_revision: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        // Per-document save serialization. The session lock is released during
        // disk I/O so ops can keep staging; only the committed snapshot prefix
        // is cleared on success.
        let _save_guard = handle
            .save
            .lock()
            .map_err(|_| DocError::Internal("文档保存锁已损坏".into()))?;
        let (path, view, view_revision, commit_count, disk_before, prior_edit) = {
            let mut session = Self::lock_session(&handle)?;
            let now = now_ms();
            self.ensure_owner(&mut session, client_id, now)?;
            if let Some(expected) = expected_view_revision {
                if expected != session.view_revision {
                    return Err(DocError::RevisionMismatch {
                        doc_id: session.doc_id.clone(),
                        expected: session.view_revision.clone(),
                        actual: expected.to_owned(),
                    });
                }
            }
            if !session.dirty && session.conflict.is_none() {
                return Ok(session.snapshot(client_id, now));
            }
            let current_disk = match self.files.read(&session.path, MAX_BYTES) {
                Ok(bytes) => files::digest(&bytes),
                Err(error) if files::is_missing(&error) => String::new(),
                Err(error) => return Err(map_read_error(&error, &session.path)),
            };
            if current_disk != session.disk_revision {
                let info = ConflictInfo {
                    doc_id: session.doc_id.clone(),
                    path: session.path.clone(),
                    base_revision: session.disk_revision.clone(),
                    disk_revision: current_disk,
                };
                session.conflict = Some(info.clone());
                session.save_state = SaveState::Conflict;
                self.sync_draft(&session);
                self.notify("document_conflict", &session, "external");
                return Err(DocError::Conflict(info));
            }
            validate_view_for_write(&session)?;
            session.save_state = SaveState::Saving;
            let prior_edit = (session.base.len() <= 2 * 1024 * 1024).then(|| session.base.clone());
            (
                session.path.clone(),
                session.view.clone(),
                session.view_revision.clone(),
                session.staged_ops.len(),
                session.disk_revision.clone(),
                prior_edit,
            )
        };
        #[cfg(test)]
        {
            let hook = self
                .save_write_hook
                .lock()
                .ok()
                .and_then(|slot| slot.clone());
            if let Some(hook) = hook {
                hook(&path);
            }
        }
        let write_result = self.files.write(&path, &view, Some(&disk_before));
        let mut session = Self::lock_session(&handle)?;
        match write_result {
            Ok(()) => {
                let new_revision = files::digest(&view);
                self.record_editor_change(&path, prior_edit);
                session.disk_revision = new_revision.clone();
                session.base = view.clone();
                session.conflict = None;
                let committed: Vec<DocOp> = if session.view_revision == view_revision {
                    session.view_revision = new_revision;
                    let committed = std::mem::take(&mut session.staged_ops);
                    session.dirty = false;
                    session.save_state = SaveState::Clean;
                    committed
                } else {
                    let take = commit_count.min(session.staged_ops.len());
                    let rest = session.staged_ops.split_off(take);
                    let committed = std::mem::replace(&mut session.staged_ops, rest);
                    session.dirty = !session.staged_ops.is_empty();
                    session.save_state = if session.dirty {
                        SaveState::Dirty
                    } else {
                        SaveState::Clean
                    };
                    committed
                };
                // Successful save keeps op history (and seen_ops) for
                // cross-save/cross-restart idempotency; mark committed ops saved.
                self.mark_ops_saved(&session.doc_id, &committed);
                self.sync_draft(&session);
                self.notify("document_changed", &session, client_id.unwrap_or("agent"));
                Ok(session.snapshot(client_id, now_ms()))
            }
            Err(error) if error.downcast_ref::<files::RevisionConflict>().is_some() => {
                let disk = self
                    .files
                    .read(&session.path, MAX_BYTES)
                    .map(|b| files::digest(&b))
                    .unwrap_or_default();
                let info = ConflictInfo {
                    doc_id: session.doc_id.clone(),
                    path: session.path.clone(),
                    base_revision: session.disk_revision.clone(),
                    disk_revision: disk,
                };
                session.conflict = Some(info.clone());
                session.save_state = SaveState::Conflict;
                self.sync_draft(&session);
                self.notify("document_conflict", &session, "external");
                Err(DocError::Conflict(info))
            }
            Err(error) => {
                session.save_state = if session.conflict.is_some() {
                    SaveState::Conflict
                } else {
                    SaveState::Dirty
                };
                self.sync_draft(&session);
                Err(DocError::Internal(error.to_string()))
            }
        }
    }

    pub fn lease(
        &self,
        doc_id: &str,
        client_id: &str,
        action: LeaseAction,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.refresh_owner(&mut session, now);
        match action {
            LeaseAction::Acquire | LeaseAction::Renew => {
                match self.active_owner(&session, now) {
                    Some(owner) if owner.client_id == client_id => {
                        let renewed = OwnerLease {
                            client_id: client_id.to_owned(),
                            expires_at: now + OWNER_LEASE_TTL_MS,
                        };
                        self.commit_owner(&mut session, Some(renewed), true);
                    }
                    Some(owner) => {
                        return Err(DocError::LeaseConflict {
                            doc_id: session.doc_id.clone(),
                            owner,
                        });
                    }
                    None => {
                        let lease = OwnerLease {
                            client_id: client_id.to_owned(),
                            expires_at: now + OWNER_LEASE_TTL_MS,
                        };
                        self.commit_owner(&mut session, Some(lease), true);
                    }
                }
            }
            LeaseAction::Release => self.release_owner_lease(&mut session, client_id),
            LeaseAction::Takeover => {
                let lease = OwnerLease {
                    client_id: client_id.to_owned(),
                    expires_at: now + OWNER_LEASE_TTL_MS,
                };
                self.commit_owner(&mut session, Some(lease), true);
            }
        }
        Ok(session.snapshot(Some(client_id), now))
    }

    /// Reconciles a session with an externally changed file (called after the
    /// watcher's stability window). Self-saves match disk_revision and are ignored.
    pub fn check_path(&self, path: &str) {
        let Ok(path) = normalize_path(path) else {
            return;
        };
        let Ok(doc_id) = DocumentId::derive(&self.workspace_id, &path) else {
            return;
        };
        let handle = match self.sessions.lock() {
            Ok(map) => map.get(doc_id.as_str()).cloned(),
            Err(_) => None,
        };
        let Some(handle) = handle else { return };
        let mut session = match Self::lock_session(&handle) {
            Ok(session) => session,
            Err(_) => return,
        };
        let bytes = match self.files.read(&path, MAX_BYTES) {
            Ok(bytes) => Some(bytes),
            Err(error) if files::is_missing(&error) => None,
            Err(_) => return,
        };
        let current = bytes
            .as_ref()
            .map(|bytes| files::digest(bytes))
            .unwrap_or_default();
        if current == session.disk_revision {
            return;
        }
        if session.dirty {
            if session
                .conflict
                .as_ref()
                .is_some_and(|conflict| conflict.disk_revision == current)
            {
                return;
            }
            session.conflict = Some(ConflictInfo {
                doc_id: session.doc_id.clone(),
                path: session.path.clone(),
                base_revision: session.disk_revision.clone(),
                disk_revision: current,
            });
            session.save_state = SaveState::Conflict;
            self.sync_draft(&session);
            self.notify("document_conflict", &session, "external");
        } else if let Some(bytes) = bytes {
            if session.reset_from_disk(bytes).is_ok() {
                session.seen_ops = self.seen_op_ids(&session.doc_id);
                self.sync_draft(&session);
                self.notify("document_changed", &session, "external");
            }
        } else {
            drop(session);
            if let Ok(mut map) = self.sessions.lock() {
                map.remove(doc_id.as_str());
            }
        }
    }

    pub fn reload(
        &self,
        doc_id: &str,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.ensure_owner(&mut session, client_id, now)?;
        let bytes = self
            .files
            .read(&session.path, MAX_BYTES)
            .map_err(|e| map_read_error(&e, &session.path))?;
        session.reset_from_disk(bytes)?;
        // Reload abandons staged ops but keeps already-saved op ids idempotent.
        session.seen_ops = self.drop_unsaved_ops(&session.doc_id);
        self.sync_draft(&session);
        Ok(session.snapshot(client_id, now_ms()))
    }

    pub fn discard(
        &self,
        doc_id: &str,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.ensure_owner(&mut session, client_id, now)?;
        session.view = session.base.clone();
        session.view_revision = session.disk_revision.clone();
        session.staged_ops.clear();
        session.seen_ops.clear();
        session.dirty = false;
        session.conflict = None;
        session.save_state = SaveState::Clean;
        self.drop_oplog(&session.doc_id);
        self.sync_draft(&session);
        Ok(session.snapshot(client_id, now_ms()))
    }

    pub fn release_lease(
        &self,
        doc_id: &str,
        client_id: &str,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.refresh_owner(&mut session, now);
        self.release_owner_lease(&mut session, client_id);
        Ok(session.snapshot(Some(client_id), now_ms()))
    }

    pub fn resolve(
        &self,
        doc_id: &str,
        action: ResolveAction,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        match action {
            ResolveAction::Reload => self.reload(doc_id, client_id),
            ResolveAction::Overwrite => self.overwrite(doc_id, client_id),
            ResolveAction::SaveAs(target) => self.save_as(doc_id, &target, client_id),
        }
    }

    fn overwrite(
        &self,
        doc_id: &str,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.ensure_owner(&mut session, client_id, now)?;
        validate_view_for_write(&session)?;
        let disk = match self.files.read(&session.path, MAX_BYTES) {
            Ok(bytes) => Some(bytes),
            Err(error) if files::is_missing(&error) => None,
            Err(error) => return Err(map_read_error(&error, &session.path)),
        };
        let mut conflict_copy = None;
        let expected_revision = if let Some(disk) = disk {
            let stamp = timestamp_utc(now);
            let mut backup = None;
            for suffix in 0..100usize {
                let candidate = backup_path(&session.path, &stamp, suffix);
                match self.files.write(&candidate, &disk, None) {
                    Ok(()) => {
                        backup = Some(candidate);
                        break;
                    }
                    Err(error) if files::is_exists(&error) => continue,
                    Err(error) => {
                        return Err(DocError::Internal(format!(
                            "无法创建冲突副本: {error}"
                        )))
                    }
                }
            }
            let backup = backup.ok_or_else(|| {
                DocError::Internal("无法创建冲突副本: 同名副本过多".into())
            })?;
            conflict_copy = Some(backup);
            Some(files::digest(&disk))
        } else {
            None
        };
        let prior_edit = (session.base.len() <= 2 * 1024 * 1024).then(|| session.base.clone());
        let write_path = session.path.clone();
        let write_result = self
            .files
            .write(&write_path, &session.view, expected_revision.as_deref());
        match write_result {
            Ok(()) => {
                let revision = files::digest(&session.view);
                self.record_editor_change(&write_path, prior_edit);
                session.disk_revision = revision.clone();
                session.view_revision = revision;
                session.base = session.view.clone();
                let committed = std::mem::take(&mut session.staged_ops);
                session.dirty = false;
                session.conflict = None;
                session.save_state = SaveState::Clean;
                self.mark_ops_saved(&session.doc_id, &committed);
                self.sync_draft(&session);
                let mut snapshot = session.snapshot(client_id, now_ms());
                snapshot.conflict_copy = conflict_copy;
                Ok(snapshot)
            }
            Err(error) if error.downcast_ref::<files::RevisionConflict>().is_some() => {
                let disk = self
                    .files
                    .read(&session.path, MAX_BYTES)
                    .map(|b| files::digest(&b))
                    .unwrap_or_default();
                let info = ConflictInfo {
                    doc_id: session.doc_id.clone(),
                    path: session.path.clone(),
                    base_revision: session.disk_revision.clone(),
                    disk_revision: disk,
                };
                session.conflict = Some(info.clone());
                session.save_state = SaveState::Conflict;
                Err(DocError::Conflict(info))
            }
            Err(error) if files::is_exists(&error) => {
                let disk = self
                    .files
                    .read(&session.path, MAX_BYTES)
                    .map(|b| files::digest(&b))
                    .unwrap_or_default();
                let info = ConflictInfo {
                    doc_id: session.doc_id.clone(),
                    path: session.path.clone(),
                    base_revision: session.disk_revision.clone(),
                    disk_revision: disk,
                };
                session.conflict = Some(info.clone());
                session.save_state = SaveState::Conflict;
                Err(DocError::Conflict(info))
            }
            Err(error) => {
                session.save_state = SaveState::Dirty;
                Err(DocError::Internal(error.to_string()))
            }
        }
    }

    fn save_as(
        &self,
        doc_id: &str,
        target: &str,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let target = normalize_path(target)?;
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.ensure_owner(&mut session, client_id, now)?;
        if target == session.path {
            return Err(DocError::InvalidInput(
                "另存路径不能与当前文件相同".into(),
            ));
        }
        validate_view_for_write(&session)?;
        match self.files.write(&target, &session.view, None) {
            Ok(()) => self.record_editor_change(&target, None),
            Err(error) if files::is_exists(&error) => {
                return Err(DocError::AlreadyExists { path: target });
            }
            Err(error) if files::is_missing(&error) => {
                return Err(DocError::InvalidInput("目标目录不存在".into()));
            }
            Err(error) => return Err(DocError::Internal(error.to_string())),
        }
        let bytes = session.view.clone();
        let old_doc_id = session.doc_id.clone();
        let committed = std::mem::take(&mut session.staged_ops);
        self.mark_ops_saved(&old_doc_id, &committed);
        drop(session);
        if let Ok(mut map) = self.sessions.lock() {
            map.remove(&old_doc_id);
        }
        self.drop_draft(&old_doc_id);
        let new_doc_id = DocumentId::derive(&self.workspace_id, &target)?;
        self.drop_draft(new_doc_id.as_str());
        let fresh = DocumentSession::new(
            self.workspace_id.clone(),
            new_doc_id.as_str().to_owned(),
            target.clone(),
            bytes,
        )?;
        let handle = Self::new_handle(fresh);
        {
            let mut map = self
                .sessions
                .lock()
                .map_err(|_| DocError::Internal("文档会话表锁已损坏".into()))?;
            map.insert(new_doc_id.as_str().to_owned(), handle.clone());
        }
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        self.acquire_owner_best_effort(&mut session, client_id, now);
        Ok(session.snapshot(client_id, now))
    }

    pub fn ensure_move_allowed(&self, from: &str, to: &str) -> Result<(), DocError> {
        let from = normalize_path(from)?;
        let to = normalize_path(to)?;
        for path in [&from, &to] {
            self.ensure_not_dirty(path)?;
        }
        Ok(())
    }

    pub fn ensure_delete_allowed(&self, path: &str) -> Result<(), DocError> {
        let path = normalize_path(path)?;
        self.ensure_not_dirty(&path)
    }

    fn ensure_not_dirty(&self, path: &str) -> Result<(), DocError> {
        let doc_id = DocumentId::derive(&self.workspace_id, path)?;
        let handle = self
            .sessions
            .lock()
            .map_err(|_| DocError::Internal("文档会话表锁已损坏".into()))?
            .get(doc_id.as_str())
            .cloned();
        if let Some(handle) = handle {
            let session = Self::lock_session(&handle)?;
            if session.dirty {
                return Err(DocError::UnsavedChanges {
                    doc_id: session.doc_id.clone(),
                    path: session.path.clone(),
                });
            }
        }
        Ok(())
    }

    pub fn on_moved(&self, from: &str, to: &str) {
        for path in [from, to] {
            self.forget_path(path);
        }
    }

    pub fn on_deleted(&self, path: &str) {
        self.forget_path(path);
    }

    fn forget_path(&self, path: &str) {
        let Ok(path) = normalize_path(path) else {
            return;
        };
        let Ok(doc_id) = DocumentId::derive(&self.workspace_id, &path) else {
            return;
        };
        if let Ok(mut map) = self.sessions.lock() {
            map.remove(doc_id.as_str());
        }
        self.drop_draft(doc_id.as_str());
        self.drop_oplog(doc_id.as_str());
        self.remove_lease_file(doc_id.as_str());
    }
}

fn backup_path(path: &str, stamp: &str, suffix: usize) -> String {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, ext) = match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    };
    let extra = if suffix == 0 {
        String::new()
    } else {
        format!("-{suffix}")
    };
    let base = format!("{stem}.conflict-{stamp}{extra}{ext}");
    if folder.is_empty() {
        base
    } else {
        format!("{folder}/{base}")
    }
}

fn timestamp_utc(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        year,
        month,
        day,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's civil-from-days algorithm (UTC).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Arc<Files>, DocumentStore) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "hello").unwrap();
        let files = Arc::new(Files::open(dir.path()).unwrap());
        let store = DocumentStore::new(files.clone());
        (dir, files, store)
    }

    fn read(path: &std::path::Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn document_id_is_deterministic_and_path_is_normalized() {
        let a = DocumentId::derive("ws1", "docs/note.txt").unwrap();
        let b = DocumentId::derive("ws1", "docs/note.txt").unwrap();
        let c = DocumentId::derive("ws2", "docs/note.txt").unwrap();
        let d = DocumentId::derive("ws1", "other.txt").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(a.as_str().len(), 32);
        for bad in ["../x", "a/../b", "a//b", "/abs", "./a", "a/"] {
            assert!(DocumentId::derive("ws1", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn text_ops_validate_base_revision_are_idempotent_and_save_atomically() {
        let (dir, _files, store) = store();
        let initial = store.open("note.txt", None).unwrap();
        assert_eq!(initial.format, DocumentFormat::Text);
        assert_eq!(initial.text.as_deref(), Some("hello"));
        let reopen = store.open("note.txt", None).unwrap();
        assert_eq!(initial.doc_id, reopen.doc_id);

        let op = |id: &str, base: &str, text: &str| DocOp {
            op_id: id.into(),
            base_revision: base.into(),
            actor: Actor::default(),
                timestamp: 0,
            kind: DocOpKind::ReplaceText { text: text.into() },
        };
        let stale = store
            .apply(&initial.doc_id, vec![op("o1", "wrong", "nope")], None)
            .unwrap_err();
        assert_eq!(stale.code(), "revision_mismatch");
        assert_eq!(stale.status(), 409);

        let applied = store
            .apply(
                &initial.doc_id,
                vec![op("o1", &initial.view_revision, "hello world")],
                None,
            )
            .unwrap();
        assert!(applied.dirty);
        assert_eq!(applied.save_state, SaveState::Dirty);
        assert_ne!(applied.view_revision, initial.disk_revision);
        assert_eq!(applied.staged_ops.len(), 1);
        assert_eq!(read(&dir.path().join("note.txt")), "hello");

        let replay = store
            .apply(
                &initial.doc_id,
                vec![op("o1", "ignored-after-idempotence", "ignored")],
                None,
            )
            .unwrap();
        assert_eq!(replay.view_revision, applied.view_revision);
        assert_eq!(replay.staged_ops.len(), 1);

        let saved = store.save(&initial.doc_id, None, None).unwrap();
        assert!(!saved.dirty);
        assert_eq!(saved.save_state, SaveState::Clean);
        assert_eq!(read(&dir.path().join("note.txt")), "hello world");
        assert_eq!(saved.disk_revision, files::digest(b"hello world"));
        assert_eq!(saved.disk_revision, saved.view_revision);
        assert!(saved.staged_ops.is_empty());
    }

    #[test]
    fn external_change_conflicts_without_overwriting_and_reload_recovers() {
        let (dir, _files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        let applied = store
            .apply(
                &opened.doc_id,
                vec![DocOp {
                    op_id: "o1".into(),
                    base_revision: opened.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: "draft".into() },
                }],
                None,
            )
            .unwrap();
        assert!(applied.dirty);
        std::fs::write(dir.path().join("note.txt"), "external").unwrap();
        let err = store.save(&opened.doc_id, None, None).unwrap_err();
        match &err {
            DocError::Conflict(info) => {
                assert_eq!(info.base_revision, opened.disk_revision);
                assert_eq!(info.disk_revision, files::digest(b"external"));
                assert_eq!(err.code(), "conflict");
                assert_eq!(err.status(), 409);
                assert!(err.message().contains("磁盘文件已更新"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(read(&dir.path().join("note.txt")), "external");
        let snap = store.open("note.txt", None).unwrap();
        assert!(snap.dirty);
        assert_eq!(snap.save_state, SaveState::Conflict);
        assert_eq!(snap.text.as_deref(), Some("draft"));
        let reloaded = store.reload(&opened.doc_id, None).unwrap();
        assert!(!reloaded.dirty);
        assert_eq!(reloaded.text.as_deref(), Some("external"));
        assert_eq!(reloaded.disk_revision, files::digest(b"external"));
        assert_eq!(reloaded.view_revision, reloaded.disk_revision);
    }

    #[test]
    fn discard_restores_baseline_without_touching_disk() {
        let (dir, _files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        store
            .apply(
                &opened.doc_id,
                vec![DocOp {
                    op_id: "o1".into(),
                    base_revision: opened.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: "draft".into() },
                }],
                None,
            )
            .unwrap();
        let discarded = store.discard(&opened.doc_id, None).unwrap();
        assert!(!discarded.dirty);
        assert_eq!(discarded.text.as_deref(), Some("hello"));
        assert_eq!(discarded.view_revision, opened.disk_revision);
        assert_eq!(read(&dir.path().join("note.txt")), "hello");
    }

    #[test]
    fn overwrite_backs_up_external_version_and_writes_draft() {
        let (dir, _files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        store
            .apply(
                &opened.doc_id,
                vec![DocOp {
                    op_id: "o1".into(),
                    base_revision: opened.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: "draft".into() },
                }],
                None,
            )
            .unwrap();
        std::fs::write(dir.path().join("note.txt"), "external").unwrap();
        assert!(store.save(&opened.doc_id, None, None).is_err());
        let resolved = store
            .resolve(&opened.doc_id, ResolveAction::Overwrite, None)
            .unwrap();
        assert!(!resolved.dirty);
        assert_eq!(read(&dir.path().join("note.txt")), "draft");
        let copy = resolved.conflict_copy.expect("conflict copy");
        assert!(copy.contains(".conflict-"), "{copy}");
        assert!(copy.ends_with(".txt"), "{copy}");
        assert_eq!(read(&dir.path().join(&copy)), "external");
        assert_eq!(resolved.disk_revision, files::digest(b"draft"));
    }

    #[test]
    fn save_as_refuses_existing_target_and_opens_new_document() {
        let (dir, _files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        store
            .apply(
                &opened.doc_id,
                vec![DocOp {
                    op_id: "o1".into(),
                    base_revision: opened.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: "copy".into() },
                }],
                None,
            )
            .unwrap();
        std::fs::write(dir.path().join("existing.txt"), "keep").unwrap();
        let err = store
            .resolve(
                &opened.doc_id,
                ResolveAction::SaveAs("existing.txt".into()),
                None,
            )
            .unwrap_err();
        assert_eq!(err.code(), "exists");
        assert_eq!(read(&dir.path().join("existing.txt")), "keep");
        assert_eq!(read(&dir.path().join("note.txt")), "hello");

        let saved = store
            .resolve(
                &opened.doc_id,
                ResolveAction::SaveAs("sub-copy.txt".into()),
                None,
            )
            .unwrap();
        assert_eq!(saved.path, "sub-copy.txt");
        assert_ne!(saved.doc_id, opened.doc_id);
        assert_eq!(read(&dir.path().join("sub-copy.txt")), "copy");
        assert!(!saved.dirty);
        assert_eq!(saved.disk_revision, files::digest(b"copy"));
        assert_eq!(read(&dir.path().join("note.txt")), "hello");
        assert!(store.path_of(&opened.doc_id).is_err());
        assert_eq!(store.path_of(&saved.doc_id).unwrap(), "sub-copy.txt");
    }

    #[test]
    fn owner_lease_acquires_expires_and_allows_takeover() {
        let (_dir, _files, store) = store();
        let a = store.open("note.txt", Some("a")).unwrap();
        assert_eq!(a.owner.as_ref().unwrap().client_id, "a");
        assert!(!a.read_only);
        let b = store.open("note.txt", Some("b")).unwrap();
        assert_eq!(b.owner.as_ref().unwrap().client_id, "a");
        assert!(b.read_only);
        let err = store
            .apply(
                &a.doc_id,
                vec![DocOp {
                    op_id: "o1".into(),
                    base_revision: a.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: "x".into() },
                }],
                Some("b"),
            )
            .unwrap_err();
        assert_eq!(err.code(), "lease_conflict");
        let handle = store.handle(&a.doc_id).unwrap();
        DocumentStore::lock_session(&handle).unwrap().owner.as_mut().unwrap().expires_at = 0;
        let b = store.open("note.txt", Some("b")).unwrap();
        assert_eq!(b.owner.as_ref().unwrap().client_id, "b");
        assert!(!b.read_only);
        let released = store.release_lease(&a.doc_id, "b").unwrap();
        assert!(released.owner.is_none());
    }

    #[test]
    fn dirty_sessions_block_move_and_delete_while_clean_sessions_auto_close() {
        let (dir, files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        store
            .apply(
                &opened.doc_id,
                vec![DocOp {
                    op_id: "o1".into(),
                    base_revision: opened.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: "draft".into() },
                }],
                None,
            )
            .unwrap();
        let err = store.ensure_move_allowed("note.txt", "moved.txt").unwrap_err();
        assert_eq!(err.status(), 409);
        assert_eq!(err.code(), "unsaved_changes");
        let err = store.ensure_delete_allowed("note.txt").unwrap_err();
        assert_eq!(err.code(), "unsaved_changes");

        store.save(&opened.doc_id, None, None).unwrap();
        store.ensure_move_allowed("note.txt", "moved.txt").unwrap();
        files.move_file("note.txt", "moved.txt").unwrap();
        store.on_moved("note.txt", "moved.txt");
        assert!(store.path_of(&opened.doc_id).is_err());
        let moved = store.open("moved.txt", None).unwrap();
        assert_ne!(moved.doc_id, opened.doc_id);
        assert_eq!(read(&dir.path().join("moved.txt")), "draft");
        store.ensure_delete_allowed("moved.txt").unwrap();
        std::fs::remove_file(dir.path().join("moved.txt")).unwrap();
        store.on_deleted("moved.txt");
        assert!(store.path_of(&moved.doc_id).is_err());
    }

    fn apply_text(store: &DocumentStore, doc_id: &str, base: &str, op_id: &str, text: &str) -> DocumentSnapshot {
        store
            .apply(
                doc_id,
                vec![DocOp {
                    op_id: op_id.into(),
                    base_revision: base.into(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: text.into() },
                }],
                None,
            )
            .unwrap()
    }

    #[test]
    fn drafts_persist_restore_and_conflict_after_restart() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, files, _store) = store();
        let drafts_root = dir.path().join("drafts");
        let store = DocumentStore::new(files.clone()).with_drafts(drafts_root.clone());
        let opened = store.open("note.txt", None).unwrap();
        apply_text(&store, &opened.doc_id, &opened.view_revision, "o1", "draft text");
        let draft_file = drafts_root.join(format!("{}.draft", opened.doc_id));
        assert!(draft_file.exists());
        assert_eq!(
            std::fs::metadata(&draft_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(store.drafts().is_empty(), "open session drafts are not recovery prompts");

        // Simulate a restart with a fresh store over the same workspace/draft root.
        let restarted = DocumentStore::new(files.clone()).with_drafts(drafts_root.clone());
        let listed = restarted.drafts();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "note.txt");
        assert!(!listed[0].disk_changed);
        let restored = restarted.restore_draft(&opened.doc_id, None).unwrap();
        assert!(restored.dirty);
        assert_eq!(restored.text.as_deref(), Some("draft text"));
        assert_eq!(restored.save_state, SaveState::Dirty);
        assert!(restored.conflict.is_none());
        restarted.save(&opened.doc_id, None, None).unwrap();
        assert!(!draft_file.exists());
        assert_eq!(read(&dir.path().join("note.txt")), "draft text");

        // Disk changes while the app is down: restore enters Conflict and keeps ops.
        let opened = restarted.open("note.txt", None).unwrap();
        apply_text(&restarted, &opened.doc_id, &opened.view_revision, "o2", "local edit");
        std::fs::write(dir.path().join("note.txt"), "external edit").unwrap();
        let third = DocumentStore::new(files.clone()).with_drafts(drafts_root.clone());
        let listed = third.drafts();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].disk_changed);
        let restored = third.restore_draft(&opened.doc_id, None).unwrap();
        assert_eq!(restored.save_state, SaveState::Conflict);
        assert_eq!(
            restored.conflict.as_ref().unwrap().disk_revision,
            files::digest(b"external edit")
        );
        assert_eq!(restored.staged_ops.len(), 1);
        assert_eq!(restored.text.as_deref(), Some("local edit"));
        let saved = third.resolve(&opened.doc_id, ResolveAction::Overwrite, None).unwrap();
        assert!(!saved.dirty);
        assert!(saved.conflict_copy.is_some());
        assert_eq!(read(&dir.path().join("note.txt")), "local edit");
        assert!(!draft_file.exists());
    }

    #[test]
    fn apply_during_save_is_not_lost_and_different_docs_save_in_parallel() {
        use std::sync::Barrier;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a0").unwrap();
        std::fs::write(dir.path().join("b.txt"), "b0").unwrap();
        let files = Arc::new(Files::open(dir.path()).unwrap());
        let store = Arc::new(DocumentStore::new(files.clone()));
        let a = store.open("a.txt", None).unwrap();
        let b = store.open("b.txt", None).unwrap();
        let first = apply_text(&store, &a.doc_id, &a.view_revision, "a1", "a1");
        let second = apply_text(&store, &b.doc_id, &b.view_revision, "b1", "b1");
        assert!(first.dirty && second.dirty);

        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let hook_entered = entered.clone();
        let hook_release = release.clone();
        *store.save_write_hook.lock().unwrap() = Some(Arc::new(move |path: &str| {
            if path == "a.txt" {
                hook_entered.wait();
                hook_release.wait();
            }
        }));
        let save_store = store.clone();
        let doc_a = a.doc_id.clone();
        let saver = std::thread::spawn(move || save_store.save(&doc_a, None, None));
        entered.wait();
        // While a.txt's save is paused between snapshot and disk write, b.txt saves independently.
        let sb = store.save(&b.doc_id, None, None).unwrap();
        assert_eq!(read(&dir.path().join("b.txt")), "b1");
        assert!(!sb.dirty);
        // And a new op can be staged on the saving document.
        let latest = store.open("a.txt", None).unwrap();
        let during = apply_text(&store, &a.doc_id, &latest.view_revision, "a2", "a2");
        assert_eq!(during.staged_ops.len(), 2);
        release.wait();
        saver.join().unwrap().unwrap();
        *store.save_write_hook.lock().unwrap() = None;
        let after = store.open("a.txt", None).unwrap();
        assert_eq!(read(&dir.path().join("a.txt")), "a1");
        assert!(after.dirty, "new op must remain staged");
        assert_eq!(after.staged_ops.len(), 1);
        assert_eq!(after.staged_ops[0].op_id, "a2");
        assert_eq!(after.disk_revision, files::digest(b"a1"));
        assert_eq!(after.text.as_deref(), Some("a2"));
        let final_save = store.save(&a.doc_id, None, None).unwrap();
        assert!(!final_save.dirty);
        assert_eq!(read(&dir.path().join("a.txt")), "a2");
    }

    #[test]
    fn lease_heartbeat_renews_takes_over_and_releases() {
        let (_dir, _files, store) = store();
        let opened = store.open("note.txt", Some("a")).unwrap();
        assert_eq!(opened.owner.as_ref().unwrap().client_id, "a");
        let renewed = store.lease(&opened.doc_id, "a", LeaseAction::Renew).unwrap();
        assert_eq!(renewed.owner.as_ref().unwrap().client_id, "a");
        let err = store
            .lease(&opened.doc_id, "b", LeaseAction::Acquire)
            .unwrap_err();
        assert_eq!(err.code(), "lease_conflict");
        assert_eq!(err.status(), 409);
        let taken = store.lease(&opened.doc_id, "b", LeaseAction::Takeover).unwrap();
        assert_eq!(taken.owner.as_ref().unwrap().client_id, "b");
        assert!(!taken.read_only);
        // old owner is now read-only
        let old = store.open("note.txt", Some("a")).unwrap();
        assert!(old.read_only);
        let released = store.lease(&opened.doc_id, "b", LeaseAction::Release).unwrap();
        assert!(released.owner.is_none());
        let acquired = store.lease(&opened.doc_id, "a", LeaseAction::Acquire).unwrap();
        assert_eq!(acquired.owner.as_ref().unwrap().client_id, "a");
    }

    #[test]
    fn watcher_check_marks_external_change_conflict_and_ignores_self_save() {
        let (dir, _files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        let applied = apply_text(&store, &opened.doc_id, &opened.view_revision, "o1", "draft");
        // Self save must not trigger a conflict when the watcher later reports it.
        store.save(&opened.doc_id, None, None).unwrap();
        let _ = applied;
        store.check_path("note.txt");
        let snap = store.open("note.txt", None).unwrap();
        assert_eq!(snap.save_state, SaveState::Clean);
        assert!(snap.conflict.is_none());
        // Now stage another edit and modify disk externally.
        let snap = store.open("note.txt", None).unwrap();
        apply_text(&store, &opened.doc_id, &snap.view_revision, "o2", "local");
        std::fs::write(dir.path().join("note.txt"), "external").unwrap();
        store.check_path("note.txt");
        let conflicted = store.open("note.txt", None).unwrap();
        assert_eq!(conflicted.save_state, SaveState::Conflict);
        assert_eq!(
            conflicted.conflict.as_ref().unwrap().disk_revision,
            files::digest(b"external")
        );
        assert_eq!(conflicted.staged_ops.len(), 1);
        assert_eq!(conflicted.text.as_deref(), Some("local"));
    }

    #[test]
    fn document_notice_emits_changed_and_conflict_payloads() {
        use std::sync::Arc;
        let (dir, files, _) = store();
        let events: Arc<Mutex<Vec<DocumentNotice>>> = Arc::default();
        let sink = events.clone();
        let store = DocumentStore::new(files.clone()).with_notifier(Arc::new(move |notice| {
            sink.lock().unwrap().push(notice);
        }));
        let opened = store.open("note.txt", Some("c1")).unwrap();
        apply_text(&store, &opened.doc_id, &opened.view_revision, "o1", "saved");
        store.save(&opened.doc_id, Some("c1"), None).unwrap();
        let saved = events.lock().unwrap().last().cloned().unwrap();
        assert_eq!(saved.kind, "document_changed");
        assert_eq!(saved.doc_id, opened.doc_id);
        assert_eq!(saved.origin, "c1");
        assert_eq!(saved.disk_revision, files::digest(b"saved"));

        let snap = store.open("note.txt", Some("c1")).unwrap();
        apply_text(&store, &opened.doc_id, &snap.view_revision, "o2", "draft");
        std::fs::write(dir.path().join("note.txt"), "other").unwrap();
        assert!(store.save(&opened.doc_id, Some("c1"), None).is_err());
        let conflict = events.lock().unwrap().last().cloned().unwrap();
        assert_eq!(conflict.kind, "document_conflict");
        assert_eq!(conflict.origin, "external");
        assert_eq!(conflict.disk_revision, files::digest(b"other"));
    }
    #[test]
    fn twenty_ops_during_save_are_kept_in_order() {
        use std::sync::Barrier;
        let (dir, files, _) = store();
        let store = Arc::new(DocumentStore::new(files.clone()));
        let opened = store.open("note.txt", None).unwrap();
        apply_text(&store, &opened.doc_id, &opened.view_revision, "base", "base");
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let hook_entered = entered.clone();
        let hook_release = release.clone();
        *store.save_write_hook.lock().unwrap() = Some(Arc::new(move |_| {
            hook_entered.wait();
            hook_release.wait();
        }));
        let save_store = store.clone();
        let doc_id = opened.doc_id.clone();
        let saver = std::thread::spawn(move || save_store.save(&doc_id, None, None));
        entered.wait();
        let mut revision = store.open("note.txt", None).unwrap().view_revision;
        for index in 0..20 {
            let snapshot = apply_text(
                &store,
                &opened.doc_id,
                &revision,
                &format!("op-{index}"),
                &format!("text-{index}"),
            );
            revision = snapshot.view_revision;
        }
        release.wait();
        let saved = saver.join().unwrap().unwrap();
        *store.save_write_hook.lock().unwrap() = None;
        assert!(saved.dirty);
        assert_eq!(saved.staged_ops.len(), 20);
        assert_eq!(read(&dir.path().join("note.txt")), "base");
        let final_save = store.save(&opened.doc_id, None, None).unwrap();
        assert!(!final_save.dirty);
        assert!(final_save.staged_ops.is_empty());
        assert_eq!(final_save.text.as_deref(), Some("text-19"));
        assert_eq!(read(&dir.path().join("note.txt")), "text-19");
    }
}

#[cfg(test)]
mod office_session_tests {
    use super::*;
    use std::io::Write;

    fn package(part: &str, xml: &str) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file(part, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(xml.as_bytes()).unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn workspace(files: &[(&str, Vec<u8>)]) -> (tempfile::TempDir, DocumentStore) {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in files {
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        let root = Arc::new(Files::open(dir.path()).unwrap());
        (dir, DocumentStore::new(root))
    }

    #[test]
    fn docx_and_xlsx_ops_save_through_the_session_store() {
        let docx_xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p></w:body></w:document>"#;
        let xlsx_xml = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>old</t></is></c><c r="C1"><v>42</v></c></row></sheetData></worksheet>"#;
        let (dir, store) = workspace(&[
            ("test.docx", package("word/document.xml", docx_xml)),
            ("test.xlsx", package("xl/worksheets/sheet1.xml", xlsx_xml)),
        ]);

        let docx = store.open("test.docx", None).unwrap();
        assert_eq!(docx.format, DocumentFormat::Docx);
        assert_eq!(docx.blocks.as_ref().unwrap()[0].text, "old");
        let applied = store
            .apply(
                &docx.doc_id,
                vec![DocOp {
                    op_id: "d1".into(),
                    base_revision: docx.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceOfficeBlocks {
                        edits: vec![OfficeEdit { id: 0, text: "中文 & <new>".into() }],
                    },
                }],
                None,
            )
            .unwrap();
        assert_eq!(applied.blocks.as_ref().unwrap()[0].text, "中文 & <new>");
        let saved = store.save(&docx.doc_id, None, None).unwrap();
        let disk = std::fs::read(dir.path().join("test.docx")).unwrap();
        assert_eq!(saved.disk_revision, files::digest(&disk));
        assert_eq!(saved.disk_revision, saved.view_revision);

        let xlsx = store.open("test.xlsx", None).unwrap();
        assert_eq!(xlsx.blocks.as_ref().unwrap().len(), 2);
        let applied = store
            .apply(
                &xlsx.doc_id,
                vec![DocOp {
                    op_id: "x1".into(),
                    base_revision: xlsx.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceOfficeBlocks {
                        edits: vec![
                            OfficeEdit { id: 0, text: "new".into() },
                            OfficeEdit { id: 1, text: "13.5".into() },
                        ],
                    },
                }],
                None,
            )
            .unwrap();
        assert!(applied.dirty);
        let saved = store.save(&xlsx.doc_id, None, None).unwrap();
        assert_eq!(saved.disk_revision, files::digest(&std::fs::read(dir.path().join("test.xlsx")).unwrap()));

        // Reload and discard resolve paths.
        let staged = store
            .apply(
                &xlsx.doc_id,
                vec![DocOp {
                    op_id: "x2".into(),
                    base_revision: saved.view_revision.clone(),
                    actor: Actor::default(),
                timestamp: 0,
                    kind: DocOpKind::ReplaceText { text: "bad".into() },
                }],
                None,
            );
        assert_eq!(staged.unwrap_err().code(), "invalid_input");
        let reloaded = store
            .resolve(&xlsx.doc_id, ResolveAction::Reload, None)
            .unwrap();
        assert!(!reloaded.dirty);
        assert_eq!(reloaded.disk_revision, saved.disk_revision);
    }
}

#[cfg(test)]
mod p2_tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Arc<Files>, DocumentStore) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "hello").unwrap();
        let files = Arc::new(Files::open(dir.path()).unwrap());
        let store = DocumentStore::new(files.clone());
        (dir, files, store)
    }

    fn text_op(op_id: &str, base: &str, text: &str, actor: Actor) -> DocOp {
        DocOp {
            op_id: op_id.into(),
            base_revision: base.into(),
            actor,
            timestamp: 0,
            kind: DocOpKind::ReplaceText { text: text.into() },
        }
    }

    #[test]
    fn ops_record_actor_and_timestamp_and_replay_after_save_is_idempotent() {
        let (dir, _files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        let actor = Actor::Agent {
            task: Some(7),
            turn: Some("turn-1".into()),
        };
        let snapshot = store
            .apply(
                &opened.doc_id,
                vec![text_op("op-1", &opened.view_revision, "v1", actor.clone())],
                None,
            )
            .unwrap();
        assert_eq!(snapshot.staged_ops.len(), 1);
        assert_eq!(snapshot.staged_ops[0].actor, actor);
        assert!(snapshot.staged_ops[0].timestamp > 0);
        let saved = store.save(&opened.doc_id, None, None).unwrap();
        assert!(!saved.dirty);
        assert_eq!(std::fs::read_to_string(dir.path().join("note.txt")).unwrap(), "v1");

        // Replaying an already-committed op_id is a no-op even with a stale base.
        let replay = store
            .apply(
                &opened.doc_id,
                vec![text_op("op-1", "stale-base", "ignored", Actor::default())],
                None,
            )
            .unwrap();
        assert_eq!(replay.view_revision, saved.view_revision);
        assert!(replay.staged_ops.is_empty());
        assert_eq!(std::fs::read_to_string(dir.path().join("note.txt")).unwrap(), "v1");
    }

    #[test]
    fn draft_persists_actor_and_timestamp() {
        let (dir, files, _) = store();
        let root = dir.path().join("drafts");
        let store = DocumentStore::new(files).with_drafts(root);
        let opened = store.open("note.txt", None).unwrap();
        let actor = Actor::Agent {
            task: Some(3),
            turn: Some("t-9".into()),
        };
        let snapshot = store
            .apply(
                &opened.doc_id,
                vec![text_op("op-a", &opened.view_revision, "draft", actor.clone())],
                None,
            )
            .unwrap();
        let draft_file = dir.path().join("drafts").join(format!("{}.draft", opened.doc_id));
        assert!(draft_file.exists());
        let restarted = DocumentStore::new(Arc::new(Files::open(dir.path()).unwrap())).with_drafts(dir.path().join("drafts"));
        let restored = restarted.restore_draft(&opened.doc_id, None).unwrap();
        assert_eq!(restored.staged_ops.len(), 1);
        assert_eq!(restored.staged_ops[0].actor, actor);
        assert_eq!(restored.staged_ops[0].timestamp, snapshot.staged_ops[0].timestamp);
        assert!(restored.staged_ops[0].timestamp > 0);
    }

    #[test]
    fn direct_write_guard_blocks_open_paths_and_close_restores_access() {
        let (dir, _files, store) = store();
        let absolute = dir.path().join("note.txt");
        assert!(store.check_direct_write(&absolute).is_ok());
        let opened = store.open("note.txt", None).unwrap();
        let error = store.check_direct_write(&absolute).unwrap_err();
        assert!(error.contains("doc_read") && error.contains("doc_apply"), "{error}");
        assert!(store.check_direct_write(std::path::Path::new("note.txt")).is_err());

        let dirty = store
            .apply(
                &opened.doc_id,
                vec![text_op("op-dirty", &opened.view_revision, "changed", Actor::default())],
                None,
            )
            .unwrap();
        assert!(dirty.dirty);
        assert_eq!(store.close(&opened.doc_id).unwrap_err().code(), "unsaved_changes");
        store.discard(&opened.doc_id, None).unwrap();
        store.close(&opened.doc_id).unwrap();
        assert!(store.check_direct_write(&absolute).is_ok());
        assert!(store.snapshot(&opened.doc_id, None).is_err());
    }

    #[test]
    fn editor_changes_record_original_for_changes_and_diff() {
        let (dir, _files, store) = store();
        let opened = store.open("note.txt", None).unwrap();
        store
            .apply(
                &opened.doc_id,
                vec![text_op("op-e", &opened.view_revision, "new body", Actor::default())],
                None,
            )
            .unwrap();
        assert!(store.editor_changes().is_empty());
        let saved = store.save(&opened.doc_id, None, None).unwrap();
        assert_eq!(store.editor_changes(), vec!["note.txt".to_string()]);
        assert_eq!(store.editor_original("note.txt").as_deref(), Some(b"hello".as_slice()));
        let other = store.open("note.txt", None).unwrap();
        assert_eq!(other.view_revision, saved.view_revision);
        store
            .apply(
                &other.doc_id,
                vec![text_op("op-e2", &other.view_revision, "third", Actor::default())],
                None,
            )
            .unwrap();
        store.save(&other.doc_id, None, None).unwrap();
        // The first original baseline is kept even after a second save.
        assert_eq!(store.editor_original("note.txt").as_deref(), Some(b"hello".as_slice()));
        let _ = dir;
    }
}

#[cfg(test)]
mod p3_tests;
