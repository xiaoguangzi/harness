//! Controlled document transactions (P1).
//!
//! A transaction is `prepare` (short lock: validate permission, lease, op_id,
//! base_revision and selection scope; copy the view; release the lock) ->
//! compute outside the lock (Rust OOXML engine or restricted Node engine) ->
//! independent Rust validation of the candidate and changed-part allow-list ->
//! `commit` (re-lock, re-check revision/lease, stage a versioned draft
//! snapshot). Candidates are stored by digest; recovery restores verified
//! bytes instead of re-running an external engine.

use super::capabilities::{ReadOnlyReason, WriteBackend, capabilities, capabilities_with, support};
use super::{
    Actor, CellEdit, DocError, DocOp, DocOpKind, DocumentFormat, DocumentId, DocumentSession,
    DocumentSnapshot, DocumentStore, SaveState, SheetRef, map_read_error, normalize_path, now_ms,
    office, zip_guard,
};
use crate::files::MAX_BYTES;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

pub const CANDIDATE_TTL_MS: u64 = 120_000;
pub const MAX_CANDIDATES_PER_DOC: usize = 4;
pub const MAX_SELECTION_TEXT_CHARS: usize = 20_000;
pub const MAX_HISTORY_VERSIONS: usize = 32;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Selection {
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub slide: Option<u32>,
    #[serde(default)]
    pub shape: Option<String>,
    #[serde(default)]
    pub shape_id: Option<u32>,
    #[serde(default)]
    pub sheet: Option<super::SheetRef>,
    #[serde(default)]
    pub range: Option<String>,
    /// PPTX: preferred stable object identity (a16:creationId GUID).
    #[serde(default)]
    pub creation_id: Option<String>,
    /// PPTX: enclosing group cNvPr ids (outermost first) for grouped objects.
    #[serde(default)]
    pub group_path: Option<Vec<u32>>,
    /// DOCX: character range (UTF-16 code units) inside the selected block.
    #[serde(default)]
    pub start: Option<u32>,
    #[serde(default)]
    pub end: Option<u32>,
    /// DOCX: expected selected text (anchor check).
    #[serde(default)]
    pub expected_text: Option<String>,
}

impl Selection {
    pub fn has_locator(&self) -> bool {
        self.slide.is_some()
            || self.shape.is_some()
            || self.shape_id.is_some()
            || self.block_id.is_some()
            || self.range.is_some()
            || self.creation_id.is_some()
    }
}

/// Bounds in English Metric Units (EMU): x, y, cx, cy.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bounds {
    pub x: i64,
    pub y: i64,
    pub cx: i64,
    pub cy: i64,
}

/// Run font attributes for set_font (PPTX Node engine).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FontStyle {
    #[serde(default)]
    pub font_size_pt: Option<f64>,
    #[serde(default)]
    pub bold: Option<bool>,
    #[serde(default)]
    pub italic: Option<bool>,
    #[serde(default)]
    pub underline: Option<bool>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub font_family: Option<String>,
}

/// Structured action produced by the model or a fixed action replay. Raw XML,
/// scripts and file paths are never accepted.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SelectionOp {
    pub op: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub shape: Option<String>,
    #[serde(default)]
    pub shape_id: Option<u32>,
    #[serde(default)]
    pub slide: Option<u32>,
    #[serde(default)]
    pub sheet: Option<super::SheetRef>,
    #[serde(default)]
    pub cell: Option<String>,
    #[serde(default)]
    pub value: Option<super::CellValue>,
    #[serde(default)]
    pub formula: Option<String>,
    /// Fixed-action replay id (idempotency key) for selection actions.
    /// PPTX: preferred stable identity (creationId) for the target object.
    #[serde(default)]
    pub creation_id: Option<String>,
    /// PPTX set_transform / add_element: bounds in EMU.
    #[serde(default, rename = "box")]
    pub bounds: Option<Bounds>,
    #[serde(default)]
    pub offset: Option<Bounds>,
    #[serde(default)]
    pub rot_deg: Option<f64>,
    #[serde(default)]
    pub font: Option<FontStyle>,
    /// PPTX reorder_element: front|back|forward|backward.
    #[serde(default)]
    pub dir: Option<String>,
    /// PPTX add_element: textbox|rect|roundRect|ellipse|picture.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub paragraphs: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub fill: Option<String>,
    #[serde(default)]
    pub src: Option<String>,
    /// PPTX move_slide target index (0-based).
    #[serde(default)]
    pub to: Option<u32>,
    /// XLSX apply_cells: batch of cell edits (values, formulas, clears, styles).
    #[serde(default)]
    pub edits: Option<Vec<CellEdit>>,
    /// DOCX: selected block and character range (UTF-16 code units).
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub start: Option<u32>,
    #[serde(default)]
    pub end: Option<u32>,
    #[serde(default)]
    pub expected_text: Option<String>,
    #[serde(default)]
    pub replacement: Option<String>,
    /// DOCX: style id for set_paragraph_style / replace_paragraph_runs.
    #[serde(default)]
    pub style: Option<String>,
    /// DOCX: paragraph type for replace_paragraph_runs.
    #[serde(default)]
    pub paragraph_type: Option<String>,
    /// DOCX: rich run list for replace_paragraph_runs / insert_paragraph.
    #[serde(default)]
    pub runs: Option<Vec<serde_json::Value>>,
    /// DOCX: target for merge_paragraphs (block merged into).
    #[serde(default)]
    pub into: Option<String>,
    /// DOCX: image display size in px.
    #[serde(default)]
    pub width_px: Option<f64>,
    #[serde(default)]
    pub height_px: Option<f64>,
    /// DOCX: table cell coordinates / edit type.
    #[serde(default)]
    pub row: Option<usize>,
    #[serde(default)]
    pub col: Option<usize>,
    #[serde(default)]
    pub table: Option<usize>,
    #[serde(default)]
    pub edit: Option<String>,
    /// DOCX: list kind (bullet|ordered) for replace_paragraph_list; None removes.
    #[serde(default)]
    pub list_kind: Option<String>,
    #[serde(default)]
    pub num_id: Option<String>,
    #[serde(default)]
    pub ilvl: Option<u8>,
    #[serde(default)]
    pub paras: Option<Vec<Vec<serde_json::Value>>>,
    #[serde(default)]
    pub list: Option<serde_json::Value>,
    #[serde(default)]
    pub at: Option<u32>,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub op_id: Option<String>,
    #[serde(default)]
    pub base_revision: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScopeCheck {
    pub ok: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffEntry {
    pub part: String,
    pub status: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AffectedObject {
    pub slide: Option<u32>,
    pub shape: Option<String>,
    pub shape_id: Option<u32>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub changed: bool,
    /// P2: stable identity and rich-text/geometry before-after evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_runs: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_runs: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_box: Option<[i64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_box: Option<[i64; 4]>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CandidateDiff {
    pub parts: Vec<DiffEntry>,
    pub affected: Vec<AffectedObject>,
    pub changed_entries: usize,
    pub unexpected_entries: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CandidateSummary {
    pub op_id: String,
    pub base_revision: String,
    pub candidate_revision: String,
    pub candidate_digest: String,
    pub expires_at: u64,
    pub created_at: u64,
    pub source: String,
    pub actor: Actor,
    pub backend: WriteBackend,
    pub ops: Vec<DocOp>,
    pub selection: Option<Selection>,
    pub allowed_ops: Vec<String>,
    pub affected: Vec<AffectedObject>,
    pub diff: CandidateDiff,
    pub scope: Option<ScopeCheck>,
    pub expired: bool,
    pub replay: bool,
    /// XLSX (P3): computed formula state after the candidate (trusted cache,
    /// interactive trial, pending recalculation or error), keyed `Sheet!A1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formulas: Option<serde_json::Value>,
    /// XLSX (P3): gateway diff summary (changed / allowed / removed / added).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<serde_json::Value>,
    /// XLSX (P3): per-cell before/after list for the edited cells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cells: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PreparedResult {
    pub candidate: CandidateSummary,
    pub snapshot: DocumentSnapshot,
    pub replayed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineStatus {
    pub available: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub version: String,
    pub parent: Option<String>,
    pub op_id: Option<String>,
    pub actor: Option<Actor>,
    pub source: String,
    pub summary: String,
    pub undone: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InspectResult {
    pub doc_id: String,
    pub path: String,
    pub format: DocumentFormat,
    pub backend: WriteBackend,
    pub view_revision: String,
    pub disk_revision: String,
    pub capabilities: super::capabilities::Capabilities,
    pub read_only: bool,
    pub read_only_reason: Option<ReadOnlyReason>,
    pub engine: EngineStatus,
    pub pending: Vec<CandidateSummary>,
    pub history: Vec<HistoryEntry>,
    pub can_undo: bool,
    pub can_redo: bool,
    /// P5 rollout summary for this session (per-capability switches, source,
    /// admin-readable reason, rollback availability).
    #[serde(default)]
    pub switches: Option<super::capabilities::EffectiveSwitches>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CommitResult {
    pub snapshot: DocumentSnapshot,
    pub result: CandidateSummary,
    pub replayed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TxnRequest {
    #[serde(default)]
    pub ops: Vec<DocOp>,
    /// Structured selection actions (fixed action replay) converted via the
    /// capability table and scope check.
    #[serde(default)]
    pub actions: Vec<SelectionOp>,
    #[serde(default)]
    pub base_revision: Option<String>,
    #[serde(default)]
    pub selection: Option<Selection>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub backend: Option<WriteBackend>,
    /// For selection requests: expected digest of the selected object/text.
    #[serde(default)]
    pub expected_digest: Option<String>,
    #[serde(default)]
    pub allowed_ops: Option<Vec<String>>,
}

/// Restricted Node engine request: bytes + allow-listed op only. No paths,
/// scripts or network access are ever passed to the engine.
#[derive(Clone, Debug)]
pub struct NodeEngineRequest {
    pub bytes: Vec<u8>,
    pub op: String,
    pub selection: Selection,
    pub text: String,
    pub selection_digest: String,
    /// Structured allow-listed action for the Node engine (P2). Never contains
    /// paths, scripts or network URLs; validated by Rust before dispatch.
    /// Shape: `{action, slide, shapeId|creationId|durable, ...}` with 1-based
    /// slide part numbers as accepted by `slides.cjs applytxn`.
    pub action: serde_json::Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeOpOutcome {
    pub bytes: Vec<u8>,
    pub affected: Vec<AffectedObject>,
    pub warnings: Vec<String>,
    /// Engine metadata (XLSX: formula states, gateway diff summary). Never
    /// trusted for validation; Rust re-derives the allowed-change list.
    #[serde(default)]
    pub meta: serde_json::Value,
}

pub type NodeEngineFuture<'a> =
    Pin<Box<dyn Future<Output = Result<NodeOpOutcome, DocError>> + Send + 'a>>;

pub trait NodeEngine: Send + Sync {
    fn status(&self) -> EngineStatus;
    fn apply<'a>(&'a self, request: NodeEngineRequest) -> NodeEngineFuture<'a>;
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PendingCandidate {
    pub op_id: String,
    pub base_revision: String,
    pub candidate_revision: String,
    pub candidate_digest: String,
    pub expires_at: u64,
    pub created_at: u64,
    pub source: String,
    pub actor: Actor,
    pub backend: WriteBackend,
    pub ops: Vec<DocOp>,
    pub selection: Option<Selection>,
    pub allowed_ops: Vec<String>,
    pub affected: Vec<AffectedObject>,
    pub diff: CandidateDiff,
    pub scope: Option<ScopeCheck>,
    pub bytes_len: usize,
    #[serde(default)]
    pub formulas: Option<serde_json::Value>,
    #[serde(default)]
    pub engine: Option<serde_json::Value>,
    #[serde(default)]
    pub cells: Option<serde_json::Value>,
}

impl PendingCandidate {
    pub fn summary(&self, now: u64, replay: bool) -> CandidateSummary {
        CandidateSummary {
            op_id: self.op_id.clone(),
            base_revision: self.base_revision.clone(),
            candidate_revision: self.candidate_revision.clone(),
            candidate_digest: self.candidate_digest.clone(),
            expires_at: self.expires_at,
            created_at: self.created_at,
            source: self.source.clone(),
            actor: self.actor.clone(),
            backend: self.backend,
            ops: self.ops.clone(),
            selection: self.selection.clone(),
            allowed_ops: self.allowed_ops.clone(),
            affected: self.affected.clone(),
            diff: self.diff.clone(),
            scope: self.scope.clone(),
            expired: now >= self.expires_at,
            replay,
            formulas: self.formulas.clone(),
            engine: self.engine.clone(),
            cells: self.cells.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionRecord {
    pub version: String,
    pub parent: Option<String>,
    pub op_id: Option<String>,
    pub timestamp: u64,
    pub source: String,
    pub actor: Option<Actor>,
    pub summary: String,
    pub undone: bool,
    pub redo_of: Option<String>,
    /// Bytes live in the snapshot blob store keyed by digest.
    pub digest: String,
}

/// Durable transaction state persisted alongside the draft.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TxnState {
    #[serde(default)]
    pub backend: Option<WriteBackend>,
    #[serde(default)]
    pub pending: Vec<PendingCandidate>,
    #[serde(default)]
    pub versions: Vec<VersionRecord>,
    #[serde(default)]
    pub redo_stack: Vec<String>,
    #[serde(default)]
    pub version_counter: u64,
    #[serde(default)]
    pub current_version: Option<String>,
}

impl TxnState {
    pub fn active_version(&self) -> Option<&VersionRecord> {
        self.current_version
            .as_ref()
            .and_then(|version| self.versions.iter().find(|item| &item.version == version))
    }
}

pub(crate) fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Masks UUID-shaped hex runs in XML so regenerated creation ids (written by
/// the Node engine on every save) do not count as content changes.
fn normalize_xml(bytes: &[u8]) -> Vec<u8> {
    fn hex(byte: u8) -> bool {
        byte.is_ascii_hexdigit()
    }
    fn uuid_at(bytes: &[u8], start: usize) -> Option<usize> {
        // 8-4-4-4-12 hex digits (optionally braced), case-insensitive.
        let pattern = [8usize, 4, 4, 4, 12];
        let mut index = start;
        let mut consumed = 0;
        for (part, len) in pattern.iter().enumerate() {
            if part > 0 {
                if bytes.get(index) != Some(&b'-') {
                    return None;
                }
                index += 1;
            }
            for _ in 0..*len {
                if !bytes.get(index).copied().is_some_and(hex) {
                    return None;
                }
                index += 1;
                consumed += 1;
            }
        }
        let _ = consumed;
        Some(index)
    }
    let mut out = bytes.to_vec();
    let mut index = 0;
    while index < out.len() {
        if let Some(end) = uuid_at(&out, index) {
            for byte in &mut out[index..end] {
                if *byte != b'-' {
                    *byte = b'0';
                }
            }
            index = end;
        } else {
            index += 1;
        }
    }
    out
}

fn zip_parts(bytes: &[u8]) -> Option<BTreeMap<String, String>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    let mut parts = BTreeMap::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).ok()?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut body).ok()?;
        if name.ends_with(".xml") || name.ends_with(".rels") {
            body = normalize_xml(&body);
        }
        parts.insert(name, hex_digest(&body));
    }
    Some(parts)
}

/// Which OOXML parts a set of ops is expected to touch.
fn allowed_parts(
    format: DocumentFormat,
    path: &str,
    bytes: &[u8],
    candidate: &[u8],
    ops: &[DocOp],
) -> Result<BTreeSet<String>, DocError> {
    let mut allowed = BTreeSet::new();
    match format {
        DocumentFormat::Text => {
            allowed.insert("content".into());
        }
        DocumentFormat::Docx => {
            allowed.insert("word/document.xml".into());
        }
        DocumentFormat::Xlsx => {
            allowed.insert("xl/workbook.xml".into());
            allowed.insert("xl/sharedStrings.xml".into());
            let count = zip_parts(bytes)
                .map(|parts| {
                    parts
                        .keys()
                        .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
                        .count()
                })
                .unwrap_or(0);
            for index in 1..=count.max(64) {
                allowed.insert(format!("xl/worksheets/sheet{index}.xml"));
            }
        }
        DocumentFormat::Pptx => {
            let blocks = office::process(bytes, path, &[])
                .map_err(|e| DocError::InputRejected(e.to_string()))?
                .1;
            let candidate_parts: BTreeSet<String> = zip_parts(candidate)
                .map(|parts| parts.keys().cloned().collect())
                .unwrap_or_default();
            let base_parts: BTreeSet<String> = zip_parts(bytes)
                .map(|parts| parts.keys().cloned().collect())
                .unwrap_or_default();
            let ppt_ops: Vec<DocOpKind> = ops.iter().map(|op| op.kind.clone()).collect();
            if ppt_ops.iter().any(ppt_op_is_content_or_structure) {
                let base_deck = super::ppt_validate::read_deck(bytes)?;
                allowed.extend(super::ppt_validate::allowed_parts(
                    &base_deck,
                    &candidate_parts,
                    &ppt_ops
                        .iter()
                        .map(|kind| DocOp {
                            op_id: "allowed".into(),
                            base_revision: String::new(),
                            actor: Actor::default(),
                            timestamp: 0,
                            kind: kind.clone(),
                        })
                        .collect::<Vec<_>>(),
                ));
            }
            for op in ops {
                match &op.kind {
                    DocOpKind::ReplaceOfficeBlocks { edits } => {
                        for block in &blocks {
                            if edits.iter().any(|edit| edit.id == block.id) {
                                if let Some(slide) = block.slide {
                                    allowed.insert(format!("ppt/slides/slide{slide}.xml"));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            // Content types may be touched by picture media / structural changes;
            // the byte-level verification in ppt_validate decides what really is
            // allowed for those parts. The base and candidate part sets are
            // compared explicitly there.
            let _ = base_parts;
        }
    }
    Ok(allowed)
}

fn ppt_op_is_content_or_structure(kind: &DocOpKind) -> bool {
    matches!(
        kind,
        DocOpKind::SetShapeText { .. }
            | DocOpKind::SetShapeRuns { .. }
            | DocOpKind::SetTransform { .. }
            | DocOpKind::SetFont { .. }
            | DocOpKind::ReorderElement { .. }
            | DocOpKind::AddElement { .. }
            | DocOpKind::DuplicateSlide { .. }
            | DocOpKind::DeleteSlide { .. }
            | DocOpKind::AddBlankSlide { .. }
            | DocOpKind::MoveSlide { .. }
    )
}

/// Independent Rust validation of a candidate: zip guard, re-parse, changed
/// parts allow-list, and unselected OOXML objects unchanged.
pub(crate) fn validate_candidate(
    format: DocumentFormat,
    path: &str,
    base: &[u8],
    candidate: &[u8],
    ops: &[DocOp],
) -> Result<CandidateDiff, DocError> {
    if candidate.len() > super::MAX_BYTES {
        return Err(DocError::TooLarge("候选文件超过 32 MiB 上限".into()));
    }
    if format == DocumentFormat::Text {
        std::str::from_utf8(candidate)
            .map_err(|_| DocError::InputRejected("候选文本不是有效的 UTF-8".into()))?;
        if candidate.contains(&0) {
            return Err(DocError::InputRejected("候选文本包含 NUL 字符".into()));
        }
        if candidate == base {
            return Err(DocError::InputRejected("候选内容与原内容相同".into()));
        }
        return Ok(CandidateDiff {
            parts: vec![DiffEntry {
                part: "content".into(),
                status: "modified".into(),
            }],
            affected: Vec::new(),
            changed_entries: 1,
            unexpected_entries: Vec::new(),
        });
    }
    zip_guard::validate_zip(candidate)
        .map_err(|e| DocError::InputRejected(format!("候选未通过 ZIP 安全校验: {e}")))?;
    if format == DocumentFormat::Docx
        && ops.iter().all(|op| op.op_id.starts_with("docx:"))
        && !ops.is_empty()
    {
        let (changed, _before, _after) =
            super::docx_validate::validate_docx_candidate(base, candidate, ops)?;
        return Ok(CandidateDiff {
            changed_entries: changed.len(),
            parts: changed
                .into_iter()
                .map(|(part, status)| DiffEntry {
                    part,
                    status: status.into(),
                })
                .collect(),
            affected: Vec::new(),
            unexpected_entries: Vec::new(),
        });
    }
    if format == DocumentFormat::Xlsx
        && ops
            .iter()
            .any(|op| super::xlsx_validate::is_xlsx_op(&op.kind))
    {
        let (changed, _affected, _) =
            super::xlsx_validate::validate_xlsx_candidate(base, candidate, ops)?;
        return Ok(CandidateDiff {
            changed_entries: changed.len(),
            parts: changed
                .into_iter()
                .map(|(part, status)| DiffEntry {
                    part,
                    status: status.into(),
                })
                .collect(),
            affected: Vec::new(),
            unexpected_entries: Vec::new(),
        });
    }
    let before_blocks = office::process(base, path, &[])
        .map_err(|e| DocError::InputRejected(format!("原文件无法解析: {e}")))?
        .1;
    let after_blocks = office::process(candidate, path, &[])
        .map_err(|e| DocError::InputRejected(format!("候选无法重新解析: {e}")))?
        .1;
    let before =
        zip_parts(base).ok_or_else(|| DocError::InvalidInput("原文件不是 OOXML 包".into()))?;
    let after =
        zip_parts(candidate).ok_or_else(|| DocError::InputRejected("候选不是 OOXML 包".into()))?;
    let allowed = allowed_parts(format, path, base, candidate, ops)?;
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut parts = Vec::new();
    let mut unexpected = Vec::new();
    for name in names {
        let status = match (before.get(name), after.get(name)) {
            (Some(x), Some(y)) if x == y => continue,
            (Some(_), Some(_)) => "modified",
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (None, None) => continue,
        };
        if !allowed.contains(name) {
            unexpected.push(name.clone());
        }
        parts.push(DiffEntry {
            part: name.clone(),
            status: status.into(),
        });
    }
    if !unexpected.is_empty() {
        return Err(DocError::InputRejected(format!(
            "候选修改了允许范围之外的部件: {}",
            unexpected.join(", ")
        )));
    }
    if parts.is_empty() {
        return Err(DocError::InputRejected("候选内容未发生变化".into()));
    }
    if format == DocumentFormat::Pptx {
        let ppt_ops: Vec<DocOp> = ops
            .iter()
            .filter(|op| ppt_op_is_content_or_structure(&op.kind))
            .cloned()
            .collect();
        if !ppt_ops.is_empty() {
            let base_deck = super::ppt_validate::read_deck(base)?;
            let candidate_deck = super::ppt_validate::read_deck(candidate)?;
            super::ppt_validate::verify_ops(&base_deck, &candidate_deck, &ppt_ops)?;
            // Extra non-structural part changes (e.g. media files) are only
            // permitted for picture insertion and must be regular media parts.
            let structural = ppt_ops.iter().any(|op| {
                matches!(
                    op.kind,
                    DocOpKind::DuplicateSlide { .. }
                        | DocOpKind::DeleteSlide { .. }
                        | DocOpKind::AddBlankSlide { .. }
                        | DocOpKind::MoveSlide { .. }
                )
            });
            if !structural {
                // Any changed part outside slide parts / rels / content types /
                // media must have been rejected by allowed_parts already; make
                // sure no unexpected media appeared without add_element picture.
                let has_picture = ppt_ops.iter().any(|op| {
                    matches!(&op.kind, DocOpKind::AddElement { element, .. } if element == "picture")
                });
                for entry in &parts {
                    if entry.part.starts_with("ppt/media/")
                        && entry.status == "added"
                        && !has_picture
                    {
                        return Err(DocError::InputRejected(format!(
                            "候选写入了未请求的媒体部件: {}",
                            entry.part
                        )));
                    }
                }
            }
        } else {
            // Legacy Rust path: every unselected shape's text must be unchanged.
            let mut targets: Vec<(u32, Option<String>, Option<u32>)> = Vec::new();
            for op in ops {
                if let DocOpKind::SetShapeText {
                    slide,
                    shape,
                    shape_id,
                    ..
                } = &op.kind
                {
                    targets.push((*slide, shape.clone(), *shape_id));
                }
            }
            if !targets.is_empty() {
                let is_target = |b: &super::OfficeBlock| {
                    targets.iter().any(|(slide, shape, shape_id)| {
                        b.slide == Some(*slide)
                            && match (*shape_id, b.shape_id) {
                                (Some(id), Some(other)) => id == other,
                                _ => shape
                                    .as_deref()
                                    .is_some_and(|name| b.shape.as_deref() == Some(name)),
                            }
                    })
                };
                for block in &before_blocks {
                    if is_target(block) {
                        continue;
                    }
                    let unchanged = after_blocks.iter().any(|next| {
                        next.slide == block.slide
                            && next.shape == block.shape
                            && next.shape_id == block.shape_id
                            && next.text == block.text
                    });
                    if !unchanged {
                        return Err(DocError::InputRejected(format!(
                            "候选修改了未选中的对象: {:?}/{:?}",
                            block.slide, block.shape
                        )));
                    }
                }
            }
        }
    }
    Ok(CandidateDiff {
        changed_entries: parts.len(),
        parts,
        affected: Vec::new(),
        unexpected_entries: unexpected,
    })
}

fn affected_objects(
    format: DocumentFormat,
    path: &str,
    base: &[u8],
    candidate: &[u8],
    ops: &[DocOp],
) -> Result<Vec<AffectedObject>, DocError> {
    let mut objects = Vec::new();
    if format == DocumentFormat::Docx
        && ops.iter().all(|op| op.op_id.starts_with("docx:"))
        && !ops.is_empty()
    {
        return Ok(super::docx_validate::docx_affected(base, candidate, ops));
    }
    match format {
        DocumentFormat::Text => {
            for op in ops {
                if let DocOpKind::ReplaceText { text } = &op.kind {
                    objects.push(AffectedObject {
                        slide: None,
                        shape: None,
                        shape_id: None,
                        before: std::str::from_utf8(base).ok().map(str::to_owned),
                        after: Some(text.clone()),
                        changed: true,
                        creation_id: None,
                        before_runs: None,
                        after_runs: None,
                        before_box: None,
                        after_box: None,
                    });
                }
            }
        }
        DocumentFormat::Pptx
            if ops
                .iter()
                .any(|op| ppt_op_is_content_or_structure(&op.kind)) =>
        {
            let before = super::ppt_validate::read_deck(base)?;
            let after = super::ppt_validate::read_deck(candidate)?;
            let text_of =
                |deck: &super::ppt_validate::PptDeck, slide: u32, key: &str| -> Option<String> {
                    deck.slides
                        .get(&slide)?
                        .elements
                        .iter()
                        .find(|el| el.key == key)
                        .and_then(|el| super::ppt_validate::element_text(&el.xml))
                };
            let box_of =
                |deck: &super::ppt_validate::PptDeck, slide: u32, key: &str| -> Option<[i64; 4]> {
                    deck.slides
                        .get(&slide)?
                        .elements
                        .iter()
                        .find(|el| el.key == key)
                        .and_then(|el| super::ppt_validate::element_box(&el.xml))
                        .map(|(b, _)| [b.x, b.y, b.cx, b.cy])
                };
            for op in ops {
                match &op.kind {
                    DocOpKind::SetShapeText {
                        slide,
                        shape,
                        shape_id,
                        text,
                        creation_id: _,
                    } => {
                        let page = before.slides.get(slide);
                        let target = page.and_then(|page| {
                            page.elements
                                .iter()
                                .find(|el| match (shape_id, el.shape_id) {
                                    (Some(id), Some(other)) => *id == other,
                                    _ => shape.as_deref().is_some_and(|name| {
                                        el.xml.contains(&format!("name=\"{name}\""))
                                    }),
                                })
                        });
                        let key = target.map(|el| el.key.clone());
                        let (old, new, creation_id) = match key.as_deref() {
                            Some(key) => (
                                text_of(&before, *slide, key),
                                text_of(&after, *slide, key),
                                target.and_then(|el| el.creation_id.clone()),
                            ),
                            None => (None, None, None),
                        };
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: shape.clone(),
                            shape_id: shape_id.or(target.and_then(|el| el.shape_id)),
                            changed: old.as_deref() != new.as_deref().or(Some(text.as_str())),
                            before: old,
                            after: new.or_else(|| Some(text.clone())),
                            creation_id,
                            ..AffectedObject::default()
                        });
                    }
                    DocOpKind::SetShapeRuns {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        paragraphs,
                    } => {
                        let key = before
                            .slides
                            .get(slide)
                            .and_then(|page| {
                                page.elements.iter().find(|el| {
                                    creation_id.as_deref().is_some_and(|cid| {
                                        el.creation_id.as_deref().is_some_and(|o| {
                                            o.to_ascii_lowercase()
                                                .contains(&cid.to_ascii_lowercase())
                                        })
                                    }) || (creation_id.is_none() && *shape_id == el.shape_id)
                                })
                            })
                            .map(|el| el.key.clone());
                        let (old, old_runs, new_runs) = match key.as_deref() {
                            Some(key) => {
                                let old_xml = before
                                    .slides
                                    .get(slide)
                                    .and_then(|p| p.elements.iter().find(|e| e.key == key))
                                    .map(|e| e.xml.clone());
                                let new_xml = after
                                    .slides
                                    .get(slide)
                                    .and_then(|p| p.elements.iter().find(|e| e.key == key))
                                    .map(|e| e.xml.clone());
                                (
                                    text_of(&before, *slide, key),
                                    old_xml.as_deref().and_then(run_summary),
                                    new_xml.as_deref().and_then(run_summary),
                                )
                            }
                            None => (None, None, None),
                        };
                        let new_text = paragraphs
                            .iter()
                            .map(|p| {
                                p.get("runs")
                                    .and_then(|r| r.as_array())
                                    .map(|runs| {
                                        runs.iter()
                                            .filter_map(|r| r.get("text").and_then(|t| t.as_str()))
                                            .collect::<String>()
                                    })
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: shape.clone(),
                            shape_id: *shape_id,
                            changed: old.as_deref() != Some(new_text.as_str()),
                            before: old,
                            after: Some(new_text),
                            creation_id: creation_id.clone(),
                            before_runs: old_runs,
                            after_runs: new_runs,
                            before_box: None,
                            after_box: None,
                        });
                    }
                    DocOpKind::SetTransform {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        x,
                        y,
                        cx,
                        cy,
                        ..
                    } => {
                        let key = before
                            .slides
                            .get(slide)
                            .and_then(|page| {
                                page.elements.iter().find(|el| {
                                    creation_id.as_deref().is_some_and(|cid| {
                                        el.creation_id.as_deref().is_some_and(|o| {
                                            o.to_ascii_lowercase()
                                                .contains(&cid.to_ascii_lowercase())
                                        })
                                    }) || (creation_id.is_none() && *shape_id == el.shape_id)
                                })
                            })
                            .map(|el| el.key.clone());
                        let old_box = key.as_deref().and_then(|k| box_of(&before, *slide, k));
                        let new_box = key.as_deref().and_then(|k| box_of(&after, *slide, k));
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: shape.clone(),
                            shape_id: *shape_id,
                            changed: old_box != Some([*x, *y, *cx, *cy]),
                            before: None,
                            after: None,
                            creation_id: creation_id.clone(),
                            before_runs: None,
                            after_runs: None,
                            before_box: old_box,
                            after_box: new_box,
                        });
                    }
                    DocOpKind::SetFont {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        font_size_pt,
                        bold,
                        italic,
                        underline,
                        color,
                        font_family,
                    } => {
                        let key = before
                            .slides
                            .get(slide)
                            .and_then(|page| {
                                page.elements.iter().find(|el| {
                                    creation_id.as_deref().is_some_and(|cid| {
                                        el.creation_id.as_deref().is_some_and(|o| {
                                            o.to_ascii_lowercase()
                                                .contains(&cid.to_ascii_lowercase())
                                        })
                                    }) || (creation_id.is_none() && *shape_id == el.shape_id)
                                })
                            })
                            .map(|el| el.key.clone());
                        let old_xml = key.as_deref().and_then(|k| {
                            before
                                .slides
                                .get(slide)?
                                .elements
                                .iter()
                                .find(|e| e.key == k)
                                .map(|e| e.xml.clone())
                        });
                        let new_xml = key.as_deref().and_then(|k| {
                            after
                                .slides
                                .get(slide)?
                                .elements
                                .iter()
                                .find(|e| e.key == k)
                                .map(|e| e.xml.clone())
                        });
                        let old_runs = old_xml.as_deref().and_then(run_summary);
                        let new_runs = new_xml.as_deref().and_then(run_summary);
                        let before_text = text_of(&before, *slide, key.as_deref().unwrap_or(""));
                        let after_text = text_of(&after, *slide, key.as_deref().unwrap_or(""));
                        let font = serde_json::json!({
                            "fontSizePt": font_size_pt, "bold": bold, "italic": italic,
                            "underline": underline, "color": color, "fontFamily": font_family,
                        });
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: shape.clone(),
                            shape_id: *shape_id,
                            changed: old_runs != new_runs,
                            before: before_text,
                            after: after_text,
                            creation_id: creation_id.clone(),
                            before_runs: old_runs,
                            after_runs: new_runs
                                .map(|runs| serde_json::json!({ "runs": runs, "font": font })),
                            ..AffectedObject::default()
                        });
                    }
                    DocOpKind::ReorderElement {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        dir,
                    } => {
                        let key = before
                            .slides
                            .get(slide)
                            .and_then(|page| {
                                page.elements.iter().find(|el| {
                                    creation_id.as_deref().is_some_and(|cid| {
                                        el.creation_id.as_deref().is_some_and(|o| {
                                            o.to_ascii_lowercase()
                                                .contains(&cid.to_ascii_lowercase())
                                        })
                                    }) || (creation_id.is_none() && *shape_id == el.shape_id)
                                })
                            })
                            .map(|el| el.key.clone());
                        let before_index = key.as_deref().and_then(|k| {
                            before
                                .slides
                                .get(slide)?
                                .elements
                                .iter()
                                .position(|e| e.key == k)
                        });
                        let after_index = key.as_deref().and_then(|k| {
                            after
                                .slides
                                .get(slide)?
                                .elements
                                .iter()
                                .position(|e| e.key == k)
                        });
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: shape.clone(),
                            shape_id: *shape_id,
                            changed: before_index != after_index,
                            before: before_index.map(|i| format!("z={i} ({dir})")),
                            after: after_index.map(|i| format!("z={i}")),
                            creation_id: creation_id.clone(),
                            before_runs: None,
                            after_runs: None,
                            before_box: None,
                            after_box: None,
                        });
                    }
                    DocOpKind::AddElement {
                        slide,
                        offset,
                        element,
                        paragraphs,
                        ..
                    } => {
                        let before_keys: BTreeSet<String> = before
                            .slides
                            .get(slide)
                            .map(|p| p.elements.iter().map(|e| e.key.clone()).collect())
                            .unwrap_or_default();
                        let added = after.slides.get(slide).and_then(|p| {
                            p.elements.iter().find(|e| !before_keys.contains(&e.key))
                        });
                        let new_text =
                            added.and_then(|el| super::ppt_validate::element_text(&el.xml));
                        let old_count = before
                            .slides
                            .get(slide)
                            .map(|p| p.elements.len())
                            .unwrap_or(0);
                        let new_count = after
                            .slides
                            .get(slide)
                            .map(|p| p.elements.len())
                            .unwrap_or(0);
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: Some(element.clone()),
                            shape_id: added.and_then(|el| el.shape_id),
                            changed: new_count == old_count + 1,
                            before: Some(format!("{old_count} 个对象")),
                            after: Some(format!(
                                "{new_count} 个对象{}",
                                new_text
                                    .filter(|t| !t.is_empty())
                                    .map(|t| format!("，新增文本：{t}"))
                                    .or_else(|| paragraphs
                                        .as_ref()
                                        .map(|_| "，新增文本框".to_string()))
                                    .unwrap_or_default()
                            )),
                            creation_id: added.and_then(|el| el.creation_id.clone()),
                            before_runs: None,
                            after_runs: None,
                            before_box: None,
                            after_box: Some([offset[0], offset[1], offset[2], offset[3]]),
                        });
                    }
                    DocOpKind::DuplicateSlide { slide } | DocOpKind::AddBlankSlide { slide } => {
                        let added = after
                            .slides
                            .keys()
                            .find(|num| !before.slides.contains_key(num))
                            .copied();
                        let label = if matches!(op.kind, DocOpKind::DuplicateSlide { .. }) {
                            "复制幻灯片"
                        } else {
                            "新增空白页"
                        };
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: Some(label.into()),
                            shape_id: None,
                            changed: added.is_some(),
                            before: Some(format!("{} 页", before.order.len())),
                            after: Some(format!(
                                "{} 页（新页部件 {}）",
                                after.order.len(),
                                added.map(|n| n.to_string()).unwrap_or_default()
                            )),
                            creation_id: None,
                            before_runs: None,
                            after_runs: None,
                            before_box: None,
                            after_box: None,
                        });
                    }
                    DocOpKind::DeleteSlide { slide } => {
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: Some("删除幻灯片".into()),
                            shape_id: None,
                            changed: !after.slides.contains_key(slide),
                            before: Some(format!("{} 页", before.order.len())),
                            after: Some(format!("{} 页", after.order.len())),
                            creation_id: None,
                            before_runs: None,
                            after_runs: None,
                            before_box: None,
                            after_box: None,
                        });
                    }
                    DocOpKind::MoveSlide { slide, to } => {
                        let before_pos = before.order.iter().position(|n| n == slide);
                        let after_pos = after.order.iter().position(|n| n == slide);
                        objects.push(AffectedObject {
                            slide: Some(*slide),
                            shape: Some("移动幻灯片".into()),
                            shape_id: None,
                            changed: before_pos != after_pos,
                            before: Some(format!(
                                "顺序 [{}]",
                                before
                                    .order
                                    .iter()
                                    .map(|n| n.to_string())
                                    .collect::<Vec<_>>()
                                    .join(",")
                            )),
                            after: Some(format!(
                                "顺序 [{}]（请求移动到 {}）",
                                after
                                    .order
                                    .iter()
                                    .map(|n| n.to_string())
                                    .collect::<Vec<_>>()
                                    .join(","),
                                to
                            )),
                            creation_id: None,
                            before_runs: None,
                            after_runs: None,
                            before_box: None,
                            after_box: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        _ => {
            if format == DocumentFormat::Pptx {
                let before = office::process(base, path, &[])
                    .map(|(_, blocks)| blocks)
                    .unwrap_or_default();
                let after = office::process(candidate, path, &[])
                    .map(|(_, blocks)| blocks)
                    .unwrap_or_default();
                for op in ops {
                    match &op.kind {
                        DocOpKind::SetShapeText {
                            slide,
                            shape,
                            shape_id,
                            ..
                        } => {
                            let pick = |blocks: &[super::OfficeBlock]| {
                                blocks
                                    .iter()
                                    .find(|b| {
                                        b.slide == Some(*slide)
                                            && match (*shape_id, b.shape_id) {
                                                (Some(id), Some(other)) => id == other,
                                                _ => shape
                                                    .as_deref()
                                                    .is_some_and(|n| b.shape.as_deref() == Some(n)),
                                            }
                                    })
                                    .map(|b| b.text.clone())
                            };
                            let old = pick(&before);
                            let new = pick(&after);
                            objects.push(AffectedObject {
                                slide: Some(*slide),
                                shape: shape.clone(),
                                shape_id: *shape_id,
                                changed: old != new,
                                before: old,
                                after: new,
                                ..AffectedObject::default()
                            });
                        }
                        DocOpKind::SetShapeBounds {
                            slide, shape_id, ..
                        } => {
                            objects.push(AffectedObject {
                                slide: Some(*slide),
                                shape: None,
                                shape_id: Some(*shape_id),
                                before: None,
                                after: None,
                                changed: true,
                                ..AffectedObject::default()
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    Ok(objects)
}

fn run_summary(xml: &str) -> Option<serde_json::Value> {
    let _ = xml;
    // Run summary needs paragraph structure; reuse the Element readers in
    // ppt_validate through a light re-parse.
    let doc = roxmltree::Document::parse(xml).ok()?;
    let mut paragraphs = Vec::new();
    for paragraph in doc.descendants().filter(|n| office::local_name(n) == "p") {
        if paragraph
            .ancestors()
            .skip(1)
            .any(|a| office::local_name(&a) == "p")
        {
            continue;
        }
        let mut runs = Vec::new();
        for run in paragraph
            .descendants()
            .filter(|n| office::local_name(n) == "r")
        {
            let text: String = run
                .descendants()
                .filter(|n| office::local_name(n) == "t")
                .filter_map(|n| n.text())
                .collect();
            if text.is_empty() {
                continue;
            }
            let rpr = run.children().find(|n| office::local_name(&n) == "rPr");
            let attr = |name: &str| -> Option<String> {
                rpr.and_then(|p| {
                    p.attributes()
                        .find(|a| a.name() == name)
                        .map(|a| a.value().to_owned())
                })
            };
            let flag = |name: &str| attr(name).is_some_and(|v| v == "1" || v == "true");
            let sz = attr("sz")
                .and_then(|v| v.parse::<f64>().ok())
                .map(|v| v / 100.0);
            let color = rpr
                .and_then(|p| p.descendants().find(|n| office::local_name(n) == "srgbClr"))
                .and_then(|n| {
                    n.attributes()
                        .find(|a| a.name() == "val")
                        .map(|a| a.value().to_owned())
                });
            let font = rpr
                .and_then(|p| p.descendants().find(|n| office::local_name(n) == "latin"))
                .and_then(|n| {
                    n.attributes()
                        .find(|a| a.name() == "typeface")
                        .map(|a| a.value().to_owned())
                });
            let mut obj = serde_json::Map::new();
            obj.insert("text".into(), serde_json::Value::String(text));
            obj.insert("bold".into(), serde_json::Value::Bool(flag("b")));
            obj.insert("italic".into(), serde_json::Value::Bool(flag("i")));
            obj.insert("underline".into(), serde_json::Value::Bool(flag("u")));
            if let Some(sz) = sz {
                obj.insert("fontSize".into(), serde_json::json!(sz));
            }
            if let Some(color) = color {
                obj.insert(
                    "color".into(),
                    serde_json::Value::String(format!("#{color}")),
                );
            }
            if let Some(font) = font {
                obj.insert("fontFamily".into(), serde_json::Value::String(font));
            }
            runs.push(serde_json::Value::Object(obj));
        }
        if !runs.is_empty() {
            paragraphs.push(serde_json::json!({ "runs": runs }));
        }
    }
    Some(serde_json::json!(paragraphs))
}

fn find_pptx_block<'a>(
    blocks: &'a [super::OfficeBlock],
    slide: u32,
    shape: &Option<String>,
    shape_id: Option<u32>,
) -> Option<&'a super::OfficeBlock> {
    blocks.iter().find(|block| {
        block.slide == Some(slide)
            && match (shape_id, block.shape_id) {
                (Some(id), Some(other)) => id == other,
                _ => shape
                    .as_deref()
                    .is_some_and(|name| block.shape.as_deref() == Some(name)),
            }
    })
}

/// Resolves a PPTX selection to a stable block. `creation_id` wins when the
/// selection carries one; other locators are only a fallback. `None` means a
/// creation_id was given but is no longer present (stale selection).
fn locate_pptx_target(
    bytes: &[u8],
    path: &str,
    slide: Option<u32>,
    creation_id: &Option<String>,
    shape: &Option<String>,
    shape_id: Option<u32>,
) -> Result<Option<super::OfficeBlock>, DocError> {
    let blocks = office::process(bytes, path, &[])
        .map_err(|e| DocError::InputRejected(e.to_string()))?
        .1;
    let hex = |v: &str| -> String {
        v.chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    if let (Some(slide), Some(cid)) = (slide, creation_id.as_deref()) {
        let wanted = hex(cid);
        if !wanted.is_empty() {
            return Ok(blocks
                .iter()
                .find(|b| {
                    b.slide == Some(slide)
                        && b.creation_id
                            .as_deref()
                            .is_some_and(|other| hex(other).contains(&wanted))
                })
                .cloned());
        }
    }
    Ok(blocks
        .iter()
        .find(|b| {
            b.slide == slide
                && match (shape_id, b.shape_id) {
                    (Some(id), Some(other)) => id == other,
                    _ => shape
                        .as_deref()
                        .is_some_and(|name| b.shape.as_deref() == Some(name)),
                }
        })
        .cloned())
}

/// PPTX selection scope: creation_id identity wins (located in the current
/// bytes), with shape/shape_id only as fallback; expected_digest must match
/// the selected object's current text (or its sha256).
fn check_pptx_scope(
    bytes: &[u8],
    path: &str,
    selection: &Selection,
    slide: u32,
    creation_id: &Option<String>,
    shape: &Option<String>,
    shape_id: Option<u32>,
    expected_digest: Option<&str>,
) -> Result<ScopeCheck, DocError> {
    if selection.slide != Some(slide) {
        return Err(DocError::ScopeOutOfRange(format!(
            "操作目标为第 {slide} 页，超出选区 {:?}",
            selection.slide
        )));
    }
    let hex = |v: &str| -> String {
        v.chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let selected_block: Option<super::OfficeBlock>;
    if let Some(selected_cid) = selection.creation_id.as_deref() {
        let located = locate_pptx_target(
            bytes,
            path,
            Some(slide),
            &Some(selected_cid.to_owned()),
            &None,
            None,
        )?;
        let Some(block) = located else {
            return Err(DocError::ScopeOutOfRange(
                "选区对象已不存在（creation_id 校验失败，请刷新选区）".into(),
            ));
        };
        let same_identity = match creation_id.as_deref() {
            Some(op_cid) => {
                let want = hex(selected_cid);
                let have = hex(op_cid);
                have.contains(&want) || want.contains(&have)
            }
            None => match shape_id {
                Some(id) => block.shape_id == Some(id),
                None => shape
                    .as_deref()
                    .is_some_and(|n| block.shape.as_deref() == Some(n)),
            },
        };
        if !same_identity {
            return Err(DocError::ScopeOutOfRange(
                "操作目标与选区对象不一致（creation_id 校验失败）".into(),
            ));
        }
        if let Some(selected_id) = selection.shape_id {
            if block.shape_id != Some(selected_id) {
                return Err(DocError::ScopeOutOfRange(
                    "选区对象的 shape_id 已变化，请刷新选区".into(),
                ));
            }
        }
        selected_block = Some(block);
    } else if let Some(id) = selection.shape_id {
        if shape_id != Some(id) {
            return Err(DocError::ScopeOutOfRange(format!(
                "操作目标形状 id {shape_id:?} 与选区 id {id} 不一致"
            )));
        }
        selected_block = locate_pptx_target(bytes, path, Some(slide), &None, &None, Some(id))?;
        if selected_block.is_none() {
            return Err(DocError::ScopeOutOfRange(
                "选区对象已不存在（shape_id 校验失败，请刷新选区）".into(),
            ));
        }
    } else if let Some(name) = selection.shape.as_deref() {
        if shape.as_deref().is_some_and(|s| s != name) {
            return Err(DocError::ScopeOutOfRange(format!(
                "操作目标形状 {shape:?} 与选区形状 {name:?} 不一致"
            )));
        }
        selected_block = locate_pptx_target(
            bytes,
            path,
            Some(slide),
            &None,
            &Some(name.to_owned()),
            None,
        )?;
        if selected_block.is_none() {
            return Err(DocError::ScopeOutOfRange(
                "选区对象已不存在（shape 名称校验失败，请刷新选区）".into(),
            ));
        }
    } else {
        return Err(DocError::ScopeOutOfRange(
            "选区缺少 creation_id、shape 或 shape_id".into(),
        ));
    }
    if let Some(expected) = expected_digest {
        let block = selected_block.ok_or_else(|| {
            DocError::ScopeOutOfRange("选区对象不存在（expected_digest 校验失败）".into())
        })?;
        let matches =
            |actual: &str| expected == actual || expected == hex_digest(actual.as_bytes());
        if !matches(&block.text) {
            return Err(DocError::ScopeOutOfRange(
                "选区内容已变化，请刷新选区（expected_digest 校验失败）".into(),
            ));
        }
    }
    Ok(ScopeCheck {
        ok: true,
        reason: None,
    })
}

/// Validates the selection range/changed object against the base view and the
/// expected_digest (full revision, or the selected text's sha256).
pub(crate) fn check_scope(
    format: DocumentFormat,
    path: &str,
    bytes: &[u8],
    selection: &Selection,
    op: &DocOpKind,
    expected_digest: Option<&str>,
) -> Result<ScopeCheck, DocError> {
    if selection.unit.as_deref() == Some("document") {
        return Ok(ScopeCheck {
            ok: true,
            reason: None,
        });
    }
    if !selection.has_locator() {
        return Err(DocError::ScopeOutOfRange(
            "选区缺少定位信息（slide/shape/shape_id/block_id/range/creation_id）".into(),
        ));
    }
    match (format, op) {
        (
            DocumentFormat::Pptx,
            DocOpKind::SetShapeText {
                slide,
                shape,
                shape_id,
                text,
                creation_id,
            },
        ) => {
            if text.chars().count() > MAX_SELECTION_TEXT_CHARS {
                return Err(DocError::ScopeOutOfRange("操作文本超过选区协议上限".into()));
            }
            return check_pptx_scope(
                bytes,
                path,
                selection,
                *slide,
                creation_id,
                shape,
                *shape_id,
                expected_digest,
            );
        }
        (
            DocumentFormat::Pptx,
            DocOpKind::SetShapeRuns {
                slide,
                shape,
                shape_id,
                creation_id,
                paragraphs,
            },
        ) => {
            let count: usize = paragraphs
                .iter()
                .map(|p| {
                    p.get("runs")
                        .and_then(|r| r.as_array())
                        .map(|runs| {
                            runs.iter()
                                .filter_map(|r| r.get("text").and_then(|t| t.as_str()))
                                .map(|t| t.chars().count())
                                .sum::<usize>()
                        })
                        .unwrap_or(0)
                })
                .sum();
            if count > MAX_SELECTION_TEXT_CHARS {
                return Err(DocError::ScopeOutOfRange("操作文本超过选区协议上限".into()));
            }
            return check_pptx_scope(
                bytes,
                path,
                selection,
                *slide,
                creation_id,
                shape,
                *shape_id,
                expected_digest,
            );
        }
        (
            DocumentFormat::Pptx,
            DocOpKind::SetTransform {
                slide,
                shape,
                shape_id,
                creation_id,
                ..
            },
        )
        | (
            DocumentFormat::Pptx,
            DocOpKind::SetFont {
                slide,
                shape,
                shape_id,
                creation_id,
                ..
            },
        )
        | (
            DocumentFormat::Pptx,
            DocOpKind::ReorderElement {
                slide,
                shape,
                shape_id,
                creation_id,
                ..
            },
        ) => {
            return check_pptx_scope(
                bytes,
                path,
                selection,
                *slide,
                creation_id,
                shape,
                *shape_id,
                expected_digest,
            );
        }
        (DocumentFormat::Pptx, DocOpKind::AddElement { slide, .. }) => {
            // New objects have no identity yet: only the selected slide matters.
            if selection.slide != Some(*slide) {
                return Err(DocError::ScopeOutOfRange(format!(
                    "操作目标为第 {slide} 页，超出选区 {:?}",
                    selection.slide
                )));
            }
            return Ok(ScopeCheck {
                ok: true,
                reason: None,
            });
        }
        (DocumentFormat::Pptx, DocOpKind::DuplicateSlide { slide })
        | (DocumentFormat::Pptx, DocOpKind::DeleteSlide { slide })
        | (DocumentFormat::Pptx, DocOpKind::AddBlankSlide { slide })
        | (DocumentFormat::Pptx, DocOpKind::MoveSlide { slide, .. }) => {
            if selection.slide != Some(*slide) {
                return Err(DocError::ScopeOutOfRange(format!(
                    "操作目标为第 {slide} 页，超出选区 {:?}",
                    selection.slide
                )));
            }
            return Ok(ScopeCheck {
                ok: true,
                reason: None,
            });
        }
        (DocumentFormat::Xlsx, DocOpKind::SetCell { sheet, cell, .. })
        | (DocumentFormat::Xlsx, DocOpKind::SetFormula { sheet, cell, .. }) => {
            check_xlsx_scope(
                bytes,
                path,
                selection,
                sheet,
                &[(cell.as_str(), None)],
                expected_digest,
            )?;
        }
        (DocumentFormat::Xlsx, DocOpKind::ApplyCells { sheet, edits }) => {
            let cells: Vec<(&str, Option<&super::SheetRef>)> = edits
                .iter()
                .map(|edit| (edit.cell.as_str(), edit.sheet.as_ref()))
                .collect();
            check_xlsx_scope(bytes, path, selection, sheet, &cells, expected_digest)?;
        }
        (DocumentFormat::Docx, op_kind) => {
            // DOCX anchor scope: block id must match the selection, and a
            // character range (UTF-16 code units) must sit inside both the
            // selected range and the block's real text with expected_text.
            let target = docx_target_block(op_kind)
                .ok_or_else(|| DocError::ScopeOutOfRange("该 DOCX 操作不接受选区协议".into()))?;
            if target == "table" {
                // Table cell actions are scoped by table/row/col in the action
                // itself; the selection may carry the table block id or be
                // document-scoped.
            } else if let Some(selected) = selection.block_id.as_deref() {
                if selected != target {
                    return Err(DocError::ScopeOutOfRange(format!(
                        "操作段落 {target} 超出选区段落 {selected}"
                    )));
                }
            } else if selection.unit.as_deref() != Some("document") {
                return Err(DocError::ScopeOutOfRange("选区缺少 block_id".into()));
            }
            let op_range = docx_op_range(op_kind);
            if let (Some((start, end)), Some(sel_start), Some(sel_end)) =
                (op_range, selection.start, selection.end)
            {
                if start < sel_start as u64 || end > sel_end as u64 {
                    return Err(DocError::ScopeOutOfRange("操作字符范围超出选区范围".into()));
                }
            }
            if let Some((start, end, expected)) = docx_op_expectation(op_kind) {
                let blocks = office::process(bytes, path, &[])
                    .map_err(|e| DocError::InputRejected(e.to_string()))?
                    .1;
                let block = blocks
                    .iter()
                    .find(|b| b.block_id.as_deref() == Some(target.as_str()))
                    .ok_or_else(|| {
                        DocError::ScopeOutOfRange(format!("选区段落 {target} 已不存在（锚点过期）"))
                    })?;
                let slice = utf16_slice(&block.text, start, end).ok_or_else(|| {
                    DocError::ScopeOutOfRange("字符区间切在代理对中间或越界".into())
                })?;
                let expected_ok = expected
                    .as_deref()
                    .is_some_and(|value| value == slice || &hex_digest(value.as_bytes()) == slice);
                if !expected_ok {
                    return Err(DocError::ScopeOutOfRange(
                        "选区文本已变化（expected_text 校验失败，锚点已过期）".into(),
                    ));
                }
                if let Some(sel_expected) = selection.expected_text.as_deref() {
                    if sel_expected != expected.as_deref().unwrap_or("") {
                        return Err(DocError::ScopeOutOfRange(
                            "选区 expected_text 与操作不一致".into(),
                        ));
                    }
                }
            } else if let Some(expected) = expected_digest {
                // Whole-block anchor: expected text or its sha256 must match.
                let blocks = office::process(bytes, path, &[])
                    .map_err(|e| DocError::InputRejected(e.to_string()))?
                    .1;
                let actual = blocks
                    .iter()
                    .find(|b| b.block_id.as_deref() == Some(target.as_str()))
                    .map(|b| b.text.clone())
                    .unwrap_or_default();
                if actual != expected && hex_digest(actual.as_bytes()) != expected {
                    return Err(DocError::ScopeOutOfRange(
                        "选区段落内容已变化（expected_digest 校验失败）".into(),
                    ));
                }
            }
        }
        (DocumentFormat::Text, DocOpKind::ReplaceText { .. }) => {
            if let Some(range) = selection.range.as_deref() {
                if range != "document" {
                    return Err(DocError::ScopeOutOfRange(format!(
                        "文本选区范围无效: {range}"
                    )));
                }
            }
            if let Some(expected) = expected_digest {
                let actual = std::str::from_utf8(bytes).unwrap_or("");
                if actual != expected && hex_digest(actual.as_bytes()) != expected {
                    return Err(DocError::ScopeOutOfRange(
                        "选区文本已变化（expected_digest 校验失败）".into(),
                    ));
                }
            }
        }
        _ => {
            return Err(DocError::ScopeOutOfRange(
                "操作不在该选区协议允许的动作范围内".into(),
            ));
        }
    }
    Ok(ScopeCheck {
        ok: true,
        reason: None,
    })
}

/// XLSX selection scope: every edited cell must sit inside `selection.range`
/// on the selected sheet. `expected_digest` (single cell only) must match the
/// cell's current content (text, or its `=FORMULA` text).
fn check_xlsx_scope(
    bytes: &[u8],
    path: &str,
    selection: &Selection,
    sheet: &super::SheetRef,
    cells: &[(&str, Option<&super::SheetRef>)],
    expected_digest: Option<&str>,
) -> Result<(), DocError> {
    let Some(range) = selection.range.as_deref() else {
        return Err(DocError::ScopeOutOfRange("选区缺少单元格范围".into()));
    };
    let Some(box_) = parse_xlsx_range(range) else {
        return Err(DocError::ScopeOutOfRange(format!("选区范围无效: {range}")));
    };
    let same_sheet = |a: &super::SheetRef, b: &super::SheetRef| match (a, b) {
        (super::SheetRef::Name(x), super::SheetRef::Name(y)) => x == y,
        (super::SheetRef::Index(x), super::SheetRef::Index(y)) => x == y,
        _ => false,
    };
    let selected_sheet = selection.sheet.as_ref();
    if let Some(selected) = selected_sheet {
        if !same_sheet(selected, sheet) {
            return Err(DocError::ScopeOutOfRange("操作工作表与选区不一致".into()));
        }
    }
    for (cell, edit_sheet) in cells {
        if let (Some(selected), Some(edit_sheet)) = (selected_sheet, edit_sheet) {
            if !same_sheet(selected, edit_sheet) {
                return Err(DocError::ScopeOutOfRange("单元格工作表与选区不一致".into()));
            }
        }
        let pos = super::xlsx_validate::parse_a1(cell)?;
        if pos.row < box_.0 || pos.row > box_.2 || pos.col < box_.1 || pos.col > box_.3 {
            return Err(DocError::ScopeOutOfRange(format!(
                "单元格 {cell} 超出选区范围 {range}"
            )));
        }
    }
    if let Some(expected) = expected_digest {
        if cells.len() != 1 {
            return Err(DocError::ScopeOutOfRange(
                "expected_digest 只支持单单元格选区".into(),
            ));
        }
        let cell = cells[0].0.to_ascii_uppercase();
        let blocks = office::process(bytes, path, &[])
            .map_err(|e| DocError::InputRejected(e.to_string()))?
            .1;
        let target_sheet = selected_sheet.unwrap_or(sheet);
        let sheet_name = match target_sheet {
            super::SheetRef::Name(name) => Some(name.clone()),
            super::SheetRef::Index(index) => blocks
                .iter()
                .find(|b| b.sheet_index == Some(*index))
                .and_then(|b| b.sheet.clone()),
        };
        let actual = blocks
            .iter()
            .find(|b| {
                b.cell.as_deref() == Some(cell.as_str())
                    && (sheet_name.is_none() || b.sheet == sheet_name)
            })
            .map(|b| b.text.clone())
            .unwrap_or_default();
        if actual != expected && hex_digest(actual.as_bytes()) != expected {
            return Err(DocError::ScopeOutOfRange(
                "选区单元格内容已变化（expected_digest 校验失败）".into(),
            ));
        }
    }
    Ok(())
}

fn parse_xlsx_range(range: &str) -> Option<(u32, u32, u32, u32)> {
    let text = range.trim().replace('$', "").to_ascii_uppercase();
    let (left, right) = text
        .split_once(':')
        .unwrap_or((text.as_str(), text.as_str()));
    let a = super::xlsx_validate::parse_a1(left).ok()?;
    let b = super::xlsx_validate::parse_a1(right).ok()?;
    Some((
        a.row.min(b.row),
        a.col.min(b.col),
        a.row.max(b.row),
        a.col.max(b.col),
    ))
}

pub fn op_kind_name(kind: &DocOpKind) -> &'static str {
    match kind {
        DocOpKind::ReplaceText { .. } => "replace_text",
        DocOpKind::ReplaceOfficeBlocks { .. } => "replace_office_blocks",
        DocOpKind::SetCell { .. } => "set_cell",
        DocOpKind::SetFormula { .. } => "set_formula",
        DocOpKind::ApplyCells { .. } => "apply_cells",
        DocOpKind::InsertParagraph { .. } => "insert_paragraph",
        DocOpKind::DeleteParagraph { .. } => "delete_paragraph",
        DocOpKind::SetParagraphStyle { .. } => "set_paragraph_style",
        DocOpKind::SetRunFormat { .. } => "set_run_format",
        DocOpKind::SetTableCell { .. } => "set_table_cell",
        DocOpKind::DocxReplaceRange { .. } => "replace_text_range",
        DocOpKind::DocxFormatRange { .. } => "format_text_range",
        DocOpKind::DocxSetRuns { .. } => "replace_paragraph_runs",
        DocOpKind::DocxMergeParagraphs { .. } => "merge_paragraphs",
        DocOpKind::DocxImageSize { .. } => "set_image_size",
        DocOpKind::DocxSplitParagraph { .. } => "split_paragraph",
        DocOpKind::DocxTableCellRuns { .. } => "replace_table_cell_runs",
        DocOpKind::DocxTableRows { .. } => "table_edit",
        DocOpKind::DocxParagraphList { .. } => "replace_paragraph_list",
        DocOpKind::SetShapeBounds { .. } => "set_shape_bounds",
        DocOpKind::SetShapeText { .. } | DocOpKind::SetShapeRuns { .. } => "set_text",
        DocOpKind::SetTransform { .. } => "set_transform",
        DocOpKind::SetFont { .. } => "set_font",
        DocOpKind::ReorderElement { .. } => "reorder_element",
        DocOpKind::AddElement { .. } => "add_element",
        DocOpKind::DuplicateSlide { .. } => "duplicate_slide",
        DocOpKind::DeleteSlide { .. } => "delete_slide",
        DocOpKind::AddBlankSlide { .. } => "add_blank_slide",
        DocOpKind::MoveSlide { .. } => "move_slide",
    }
}

const MAX_PPTX_EMU: i64 = 100_000_000;
const MAX_PPTX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PPTX_PARAGRAPHS: usize = 40;
const MAX_PPTX_RUNS: usize = 200;

pub(crate) fn validate_op_text(text: &str) -> Result<(), DocError> {
    if text.is_empty() || text.chars().count() > MAX_SELECTION_TEXT_CHARS {
        return Err(DocError::InvalidInput("文本为空或超出上限".into()));
    }
    if text
        .chars()
        .any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'))
    {
        return Err(DocError::InvalidInput("文本包含无效控制字符".into()));
    }
    Ok(())
}

fn validate_pptx_box(x: i64, y: i64, cx: i64, cy: i64) -> Result<(), DocError> {
    if [x, y, cx, cy].iter().any(|v| v.abs() > MAX_PPTX_EMU) {
        return Err(DocError::InvalidInput("坐标超出范围（EMU）".into()));
    }
    if cx < 0 || cy < 0 {
        return Err(DocError::InvalidInput("尺寸不能为负".into()));
    }
    Ok(())
}

fn validate_hex_color(value: &str) -> Result<(), DocError> {
    let hex = value.trim_start_matches('#');
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(DocError::InvalidInput(format!("无效的颜色: {value}")));
    }
    Ok(())
}

fn validate_pptx_font(font: &FontStyle) -> Result<(), DocError> {
    if font.font_size_pt.is_none()
        && font.bold.is_none()
        && font.italic.is_none()
        && font.underline.is_none()
        && font.color.is_none()
        && font.font_family.is_none()
    {
        return Err(DocError::InvalidInput(
            "set_font 至少需要一个字体属性".into(),
        ));
    }
    if let Some(size) = font.font_size_pt {
        if !size.is_finite() || !(1.0..=400.0).contains(&size) {
            return Err(DocError::InvalidInput("字号超出范围 1..400".into()));
        }
    }
    if let Some(color) = font.color.as_deref() {
        validate_hex_color(color)?;
    }
    if let Some(family) = font.font_family.as_deref() {
        if family.trim().is_empty()
            || family.len() > 80
            || family
                .chars()
                .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '&'))
        {
            return Err(DocError::InvalidInput("字体族名称无效".into()));
        }
    }
    Ok(())
}

/// Validate a DOCX rich run list (shared by selection actions and ops).
pub(crate) fn validate_docx_runs_value(runs: &[serde_json::Value]) -> Result<(), DocError> {
    if runs.is_empty() || runs.len() > 400 {
        return Err(DocError::InvalidInput("runs 数量须为 1..400".into()));
    }
    let mut total = 0usize;
    for run in runs {
        let Some(obj) = run.as_object() else {
            return Err(DocError::InvalidInput("run 必须是对象".into()));
        };
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "text" | "bold" | "italic" | "underline" | "color"
            ) {
                return Err(DocError::InputRejected(format!("不支持的 run 字段: {key}")));
            }
        }
        let text = obj
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| DocError::InvalidInput("run 需要 text".into()))?;
        if text.contains('\n')
            || text.contains('\t')
            || text
                .chars()
                .any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'))
        {
            return Err(DocError::InvalidInput("run 文本包含非法控制字符".into()));
        }
        total += text.chars().count();
        for flag in ["bold", "italic", "underline"] {
            if run.get(flag).is_some_and(|v| !v.is_boolean()) {
                return Err(DocError::InvalidInput(format!("{flag} 必须是布尔值")));
            }
        }
        if let Some(color) = obj.get("color").and_then(|v| v.as_str()) {
            if color != "auto" {
                validate_hex_color(color.trim_start_matches('#'))?;
            }
        }
    }
    if total > MAX_SELECTION_TEXT_CHARS {
        return Err(DocError::ScopeOutOfRange("富文本超出选区协议上限".into()));
    }
    Ok(())
}

pub(crate) fn validate_docx_runs(runs: &[serde_json::Value]) -> Result<(), DocError> {
    validate_docx_runs_value(runs)
}

pub(crate) fn validate_pptx_paragraphs(paragraphs: &[serde_json::Value]) -> Result<(), DocError> {
    if paragraphs.is_empty() || paragraphs.len() > MAX_PPTX_PARAGRAPHS {
        return Err(DocError::InvalidInput("paragraphs 数量须为 1..40".into()));
    }
    let mut total = 0usize;
    for paragraph in paragraphs {
        let Some(obj) = paragraph.as_object() else {
            return Err(DocError::InvalidInput("paragraph 必须是对象".into()));
        };
        for key in obj.keys() {
            if !matches!(key.as_str(), "runs" | "align" | "level") {
                return Err(DocError::InputRejected(format!("不支持的段落字段: {key}")));
            }
        }
        if let Some(align) = obj.get("align").and_then(|v| v.as_str()) {
            if !matches!(align, "left" | "center" | "right" | "justify") {
                return Err(DocError::InvalidInput(format!("无效的段落对齐: {align}")));
            }
        }
        let runs = obj
            .get("runs")
            .and_then(|v| v.as_array())
            .ok_or_else(|| DocError::InvalidInput("paragraph 需要 runs[]".into()))?;
        if runs.is_empty() || runs.len() > MAX_PPTX_RUNS {
            return Err(DocError::InvalidInput("runs 数量须为 1..200".into()));
        }
        for run in runs {
            let Some(run) = run.as_object() else {
                return Err(DocError::InvalidInput("run 必须是对象".into()));
            };
            for key in run.keys() {
                if !matches!(
                    key.as_str(),
                    "text" | "bold" | "italic" | "underline" | "fontSize" | "fontFamily" | "color"
                ) {
                    return Err(DocError::InputRejected(format!("不支持的 run 字段: {key}")));
                }
            }
            let text = run
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| DocError::InvalidInput("run 需要 text".into()))?;
            if text.len() > 40_000 {
                return Err(DocError::InvalidInput("run 文本过长".into()));
            }
            if text
                .chars()
                .any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'))
            {
                return Err(DocError::InvalidInput("run 包含无效控制字符".into()));
            }
            total += text.chars().count();
            for flag in ["bold", "italic", "underline"] {
                if run.get(flag).is_some_and(|v| !v.is_boolean()) {
                    return Err(DocError::InvalidInput(format!("{flag} 必须是布尔值")));
                }
            }
            if let Some(size) = run.get("fontSize") {
                let ok = size
                    .as_f64()
                    .is_some_and(|v| v.is_finite() && (1.0..=400.0).contains(&v));
                if !ok {
                    return Err(DocError::InvalidInput("fontSize 超出范围".into()));
                }
            }
            if let Some(color) = run.get("color").and_then(|v| v.as_str()) {
                validate_hex_color(color)?;
            }
            if let Some(family) = run.get("fontFamily").and_then(|v| v.as_str()) {
                if family.trim().is_empty()
                    || family.len() > 80
                    || family
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '&'))
                {
                    return Err(DocError::InvalidInput("run fontFamily 无效".into()));
                }
            }
        }
    }
    if total > MAX_SELECTION_TEXT_CHARS {
        return Err(DocError::ScopeOutOfRange("富文本超出选区协议上限".into()));
    }
    Ok(())
}

fn validate_image_data_url(src: &str) -> Result<(), DocError> {
    let Some(rest) = src.strip_prefix("data:image/") else {
        return Err(DocError::InputRejected(
            "图片必须是 data:image/...;base64 数据（不允许路径或 URL）".into(),
        ));
    };
    let Some((meta, payload)) = rest.split_once(',') else {
        return Err(DocError::InputRejected("图片 data URL 格式无效".into()));
    };
    if !meta.starts_with("png;base64")
        && !meta.starts_with("jpeg;base64")
        && !meta.starts_with("jpg;base64")
        && !meta.starts_with("gif;base64")
        && !meta.starts_with("webp;base64")
    {
        return Err(DocError::InputRejected(
            "仅支持 png/jpeg/gif/webp base64 图片".into(),
        ));
    }
    if payload.is_empty()
        || !payload
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
    {
        return Err(DocError::InputRejected("图片 base64 内容无效".into()));
    }
    let bytes = base64_len(payload);
    if bytes == 0 || bytes > MAX_PPTX_IMAGE_BYTES {
        return Err(DocError::InputRejected("图片超过 2 MB 上限或为空".into()));
    }
    Ok(())
}

fn base64_len(payload: &str) -> usize {
    let trimmed = payload.trim_end_matches('=');
    trimmed.len() / 4 * 3 + (trimmed.len() % 4) * 3 / 4
}

/// DOCX: the block id a DocOpKind targets (for scope/selection checks).
fn docx_target_block(kind: &DocOpKind) -> Option<String> {
    match kind {
        DocOpKind::SetRunFormat { block_id, .. }
        | DocOpKind::SetParagraphStyle { block_id, .. }
        | DocOpKind::DocxReplaceRange { block_id, .. }
        | DocOpKind::DocxFormatRange { block_id, .. }
        | DocOpKind::DocxSetRuns { block_id, .. }
        | DocOpKind::DocxImageSize { block_id, .. }
        | DocOpKind::DocxSplitParagraph { block_id, .. }
        | DocOpKind::DocxTableCellRuns { block_id, .. }
        | DocOpKind::DocxTableRows { block_id, .. }
        | DocOpKind::DocxParagraphList { block_id, .. } => Some(block_id.clone()),
        DocOpKind::DeleteParagraph { block_id } => Some(block_id.clone()),
        DocOpKind::DocxMergeParagraphs { into_block_id, .. } => Some(into_block_id.clone()),
        DocOpKind::InsertParagraph {
            after_block_id,
            before_block_id,
            ..
        } => after_block_id.clone().or_else(|| before_block_id.clone()),
        DocOpKind::SetTableCell { .. } => Some("table".into()),
        _ => None,
    }
}

fn docx_op_range(kind: &DocOpKind) -> Option<(u64, u64)> {
    match kind {
        DocOpKind::DocxReplaceRange { start, end, .. }
        | DocOpKind::DocxFormatRange { start, end, .. } => Some((*start, *end)),
        _ => None,
    }
}

fn docx_op_expectation(kind: &DocOpKind) -> Option<(u64, u64, Option<String>)> {
    match kind {
        DocOpKind::DocxReplaceRange {
            start,
            end,
            expected,
            ..
        }
        | DocOpKind::DocxFormatRange {
            start,
            end,
            expected,
            ..
        } => Some((*start, *end, expected.clone())),
        _ => None,
    }
}

/// Slice a Rust UTF-8 string by UTF-16 code-unit offsets, refusing offsets
/// that split a surrogate pair, a combining sequence grapheme or the string's
/// UTF-8 boundary. Mirrors JS `String.prototype.slice` for well-formed input.
pub(crate) fn utf16_slice(text: &str, start: u64, end: u64) -> Option<&str> {
    let start = usize::try_from(start).ok()?;
    let end = usize::try_from(end).ok()?;
    if start > end {
        return None;
    }
    let to_byte = |target: usize| -> Option<usize> {
        let mut units = 0usize;
        for (byte, ch) in text.char_indices() {
            if units == target {
                return Some(byte);
            }
            if units > target {
                return None;
            }
            units += ch.len_utf16();
        }
        if units == target {
            Some(text.len())
        } else {
            None
        }
    };
    let a = to_byte(start)?;
    let b = to_byte(end)?;
    Some(&text[a..b])
}

/// DOCX action target block: the action's own block_id wins, else the
/// selection's block_id (anchor check happens in check_scope).
fn docx_action_block(action: &SelectionOp, selection: &Selection) -> Result<String, DocError> {
    action
        .block_id
        .clone()
        .or_else(|| selection.block_id.clone())
        .ok_or_else(|| DocError::InputRejected("DOCX 动作缺少 block_id".into()))
}

/// Converts a structured selection action into a DocOpKind, checking the
/// allowed_ops list and capability table.
pub fn selection_action_to_kind(
    format: DocumentFormat,
    backend: WriteBackend,
    selection: &Selection,
    action: &SelectionOp,
    allowed_ops: Option<&[String]>,
) -> Result<DocOpKind, DocError> {
    if let Some(allowed) = allowed_ops {
        if !allowed.iter().any(|item| item == &action.op) {
            return Err(DocError::InputRejected(format!(
                "操作 {} 不在 allowed_ops 列表中",
                action.op
            )));
        }
    }
    if let Err(reason) = support(format, backend, &action.op) {
        return Err(DocError::Unsupported(format!(
            "后端 {} 不支持 {}: {reason}",
            backend.as_str(),
            action.op
        )));
    }
    let kind = match action.op.as_str() {
        "set_text" => {
            let slide = action
                .slide
                .or(selection.slide)
                .ok_or_else(|| DocError::InvalidInput("set_text 需要 slide".into()))?;
            let shape = action.shape.clone().or_else(|| selection.shape.clone());
            let shape_id = action.shape_id.or(selection.shape_id);
            let creation_id = action
                .creation_id
                .clone()
                .or_else(|| selection.creation_id.clone());
            if let Some(paragraphs) = action.paragraphs.clone() {
                validate_pptx_paragraphs(&paragraphs)?;
                DocOpKind::SetShapeRuns {
                    slide,
                    shape,
                    shape_id,
                    creation_id,
                    paragraphs,
                }
            } else {
                let text = action.text.clone().ok_or_else(|| {
                    DocError::InvalidInput("set_text 需要 text 或 paragraphs".into())
                })?;
                validate_op_text(&text)?;
                DocOpKind::SetShapeText {
                    slide,
                    shape,
                    shape_id,
                    creation_id,
                    text,
                }
            }
        }
        "set_shape_bounds" => {
            let Some(bounds) = action.bounds.clone() else {
                return Err(DocError::InvalidInput(
                    "set_shape_bounds 需要完整坐标".into(),
                ));
            };
            if bounds.cx <= 0 || bounds.cy <= 0 {
                return Err(DocError::InvalidInput(
                    "set_shape_bounds 需要完整坐标".into(),
                ));
            }
            let shape_id = action
                .shape_id
                .or(selection.shape_id)
                .ok_or_else(|| DocError::InvalidInput("set_shape_bounds 需要 shape_id".into()))?;
            DocOpKind::SetShapeBounds {
                slide: action
                    .slide
                    .or(selection.slide)
                    .ok_or_else(|| DocError::InvalidInput("set_shape_bounds 需要 slide".into()))?,
                shape_id,
                x: bounds.x,
                y: bounds.y,
                cx: bounds.cx,
                cy: bounds.cy,
            }
        }
        "set_transform" => {
            let bounds = action.bounds.clone().ok_or_else(|| {
                DocError::InvalidInput("set_transform 需要 box:{x,y,cx,cy}".into())
            })?;
            validate_pptx_box(bounds.x, bounds.y, bounds.cx, bounds.cy)?;
            if let Some(deg) = action.rot_deg {
                if !deg.is_finite() || deg.abs() > 360.0 {
                    return Err(DocError::InvalidInput(
                        "set_transform rot_deg 超出 ±360".into(),
                    ));
                }
            }
            DocOpKind::SetTransform {
                slide: action
                    .slide
                    .or(selection.slide)
                    .ok_or_else(|| DocError::InvalidInput("set_transform 需要 slide".into()))?,
                shape: action.shape.clone().or_else(|| selection.shape.clone()),
                shape_id: action.shape_id.or(selection.shape_id),
                creation_id: action
                    .creation_id
                    .clone()
                    .or_else(|| selection.creation_id.clone()),
                x: bounds.x,
                y: bounds.y,
                cx: bounds.cx,
                cy: bounds.cy,
                rot_deg: action.rot_deg,
            }
        }
        "set_font" => {
            let font = action
                .font
                .clone()
                .ok_or_else(|| DocError::InvalidInput("set_font 需要 font".into()))?;
            validate_pptx_font(&font)?;
            DocOpKind::SetFont {
                slide: action
                    .slide
                    .or(selection.slide)
                    .ok_or_else(|| DocError::InvalidInput("set_font 需要 slide".into()))?,
                shape: action.shape.clone().or_else(|| selection.shape.clone()),
                shape_id: action.shape_id.or(selection.shape_id),
                creation_id: action
                    .creation_id
                    .clone()
                    .or_else(|| selection.creation_id.clone()),
                font_size_pt: font.font_size_pt,
                bold: font.bold,
                italic: font.italic,
                underline: font.underline,
                color: font.color,
                font_family: font.font_family,
            }
        }
        "reorder_element" => {
            let dir = action
                .dir
                .clone()
                .ok_or_else(|| DocError::InvalidInput("reorder_element 需要 dir".into()))?;
            if !["front", "back", "forward", "backward"].contains(&dir.as_str()) {
                return Err(DocError::InvalidInput("reorder_element dir 无效".into()));
            }
            DocOpKind::ReorderElement {
                slide: action
                    .slide
                    .or(selection.slide)
                    .ok_or_else(|| DocError::InvalidInput("reorder_element 需要 slide".into()))?,
                shape: action.shape.clone().or_else(|| selection.shape.clone()),
                shape_id: action.shape_id.or(selection.shape_id),
                creation_id: action
                    .creation_id
                    .clone()
                    .or_else(|| selection.creation_id.clone()),
                dir,
            }
        }
        "add_element" => {
            let offset = action
                .offset
                .clone()
                .ok_or_else(|| DocError::InvalidInput("add_element 需要 offset".into()))?;
            validate_pptx_box(offset.x, offset.y, offset.cx, offset.cy)?;
            if offset.cx <= 0 || offset.cy <= 0 {
                return Err(DocError::InvalidInput("add_element 尺寸必须为正".into()));
            }
            let element = action
                .kind
                .clone()
                .ok_or_else(|| DocError::InvalidInput("add_element 需要 kind".into()))?;
            if !["textbox", "rect", "roundRect", "ellipse", "picture"].contains(&element.as_str()) {
                return Err(DocError::InvalidInput(format!(
                    "不支持的 add_element 类型: {element}"
                )));
            }
            if let Some(fill) = action.fill.as_deref() {
                validate_hex_color(fill)?;
            }
            match element.as_str() {
                "picture" => {
                    let src = action
                        .src
                        .as_deref()
                        .ok_or_else(|| DocError::InvalidInput("picture 需要 src".into()))?;
                    validate_image_data_url(src)?;
                }
                "textbox" => {
                    let paragraphs = action
                        .paragraphs
                        .clone()
                        .ok_or_else(|| DocError::InvalidInput("textbox 需要 paragraphs".into()))?;
                    validate_pptx_paragraphs(&paragraphs)?;
                }
                _ => {
                    if action.src.is_some() {
                        return Err(DocError::InvalidInput("只有 picture 可以带 src".into()));
                    }
                    if action.paragraphs.is_some() {
                        return Err(DocError::InvalidInput(
                            "只有 textbox 可以带 paragraphs".into(),
                        ));
                    }
                }
            }
            DocOpKind::AddElement {
                slide: action
                    .slide
                    .or(selection.slide)
                    .ok_or_else(|| DocError::InvalidInput("add_element 需要 slide".into()))?,
                offset: [offset.x, offset.y, offset.cx, offset.cy],
                element,
                paragraphs: action.paragraphs.clone(),
                fill: action.fill.clone(),
                src: action.src.clone(),
            }
        }
        "duplicate_slide" => DocOpKind::DuplicateSlide {
            slide: action
                .slide
                .or(selection.slide)
                .ok_or_else(|| DocError::InvalidInput("duplicate_slide 需要 slide".into()))?,
        },
        "delete_slide" => DocOpKind::DeleteSlide {
            slide: action
                .slide
                .or(selection.slide)
                .ok_or_else(|| DocError::InvalidInput("delete_slide 需要 slide".into()))?,
        },
        "add_blank_slide" => DocOpKind::AddBlankSlide {
            slide: action
                .slide
                .or(selection.slide)
                .ok_or_else(|| DocError::InvalidInput("add_blank_slide 需要 slide".into()))?,
        },
        "move_slide" => DocOpKind::MoveSlide {
            slide: action
                .slide
                .or(selection.slide)
                .ok_or_else(|| DocError::InvalidInput("move_slide 需要 slide".into()))?,
            to: action
                .to
                .ok_or_else(|| DocError::InvalidInput("move_slide 需要 to".into()))?,
        },
        "set_cell" => DocOpKind::SetCell {
            sheet: action
                .sheet
                .clone()
                .or_else(|| selection.sheet.clone())
                .ok_or_else(|| DocError::InvalidInput("set_cell 需要 sheet".into()))?,
            cell: action
                .cell
                .clone()
                .ok_or_else(|| DocError::InvalidInput("set_cell 需要 cell".into()))?,
            value: action
                .value
                .clone()
                .ok_or_else(|| DocError::InvalidInput("set_cell 需要 value".into()))?,
        },
        "set_formula" => DocOpKind::SetFormula {
            sheet: action
                .sheet
                .clone()
                .or_else(|| selection.sheet.clone())
                .ok_or_else(|| DocError::InvalidInput("set_formula 需要 sheet".into()))?,
            cell: action
                .cell
                .clone()
                .ok_or_else(|| DocError::InvalidInput("set_formula 需要 cell".into()))?,
            formula: action
                .formula
                .clone()
                .ok_or_else(|| DocError::InvalidInput("set_formula 需要 formula".into()))?,
        },
        "apply_cells" => {
            let edits = action
                .edits
                .clone()
                .or_else(|| action.edits.clone())
                .ok_or_else(|| DocError::InvalidInput("apply_cells 需要 edits".into()))?;
            super::xlsx_validate::validate_apply_cells(&edits)?;
            DocOpKind::ApplyCells {
                sheet: action
                    .sheet
                    .clone()
                    .or_else(|| selection.sheet.clone())
                    .ok_or_else(|| DocError::InvalidInput("apply_cells 需要 sheet".into()))?,
                edits,
            }
        }
        "replace_text_range" | "format_text_range" => {
            let block_id = docx_action_block(action, selection)?;
            let start = action
                .start
                .or(selection.start)
                .ok_or_else(|| DocError::InvalidInput(format!("{} 需要 start", action.op)))?
                as u64;
            let end = action
                .end
                .or(selection.end)
                .ok_or_else(|| DocError::InvalidInput(format!("{} 需要 end", action.op)))?
                as u64;
            if end < start || end - start > MAX_SELECTION_TEXT_CHARS as u64 {
                return Err(DocError::ScopeOutOfRange("选区字符范围无效或过大".into()));
            }
            let expected = action
                .expected_text
                .clone()
                .or_else(|| selection.expected_text.clone());
            let bold = action.font.as_ref().and_then(|f| f.bold);
            let italic = action.font.as_ref().and_then(|f| f.italic);
            let underline = action.font.as_ref().and_then(|f| f.underline);
            let color = action.font.as_ref().and_then(|f| f.color.clone());
            if let Some(color) = color.as_deref() {
                if color != "auto" {
                    let hex = color.trim_start_matches('#');
                    validate_hex_color(hex)?;
                }
            }
            if action.op == "replace_text_range" {
                let replacement = action
                    .replacement
                    .clone()
                    .or_else(|| action.text.clone())
                    .ok_or_else(|| {
                        DocError::InvalidInput("replace_text_range 需要 replacement".into())
                    })?;
                if replacement.chars().count() > MAX_SELECTION_TEXT_CHARS {
                    return Err(DocError::ScopeOutOfRange("替换文本超出上限".into()));
                }
                if replacement.chars().any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\n' | '\t')) {
                    return Err(DocError::InputRejected("替换文本包含非法控制字符".into()));
                }
                DocOpKind::DocxReplaceRange {
                    block_id,
                    start,
                    end,
                    expected,
                    replacement,
                    bold,
                    italic,
                    underline,
                    color,
                }
            } else {
                if bold.is_none() && italic.is_none() && underline.is_none() && color.is_none() {
                    return Err(DocError::InvalidInput(
                        "format_text_range 需要至少一个字体属性".into(),
                    ));
                }
                DocOpKind::DocxFormatRange {
                    block_id,
                    start,
                    end,
                    expected,
                    bold,
                    italic,
                    underline,
                    color,
                }
            }
        }
        "replace_paragraph_runs" => {
            let block_id = docx_action_block(action, selection)?;
            let runs = action
                .runs
                .clone()
                .ok_or_else(|| DocError::InvalidInput("replace_paragraph_runs 需要 runs".into()))?;
            validate_docx_runs(&runs)?;
            DocOpKind::DocxSetRuns {
                block_id,
                runs,
                style: action.style.clone(),
                paragraph_type: action.paragraph_type.clone(),
                list: action.list.clone(),
            }
        }
        "merge_paragraphs" => {
            let block_id = docx_action_block(action, selection)?;
            let into = action
                .into
                .clone()
                .or_else(|| action.into.clone())
                .ok_or_else(|| DocError::InvalidInput("merge_paragraphs 需要 into".into()))?;
            DocOpKind::DocxMergeParagraphs {
                into_block_id: into,
                block_id,
            }
        }
        "set_image_size" => {
            let block_id = docx_action_block(action, selection)?;
            let width = action
                .width_px
                .ok_or_else(|| DocError::InvalidInput("set_image_size 需要 width_px".into()))?;
            let height = action
                .height_px
                .ok_or_else(|| DocError::InvalidInput("set_image_size 需要 height_px".into()))?;
            if !width.is_finite()
                || !height.is_finite()
                || width <= 4.0
                || width >= 4000.0
                || height <= 4.0
                || height >= 4000.0
            {
                return Err(DocError::InvalidInput("图片尺寸超出范围".into()));
            }
            DocOpKind::DocxImageSize {
                block_id,
                width_px: width,
                height_px: height,
            }
        }
        "split_paragraph" => {
            let block_id = docx_action_block(action, selection)?;
            let at = action
                .start
                .or(action.at)
                .or(selection.start)
                .ok_or_else(|| DocError::InvalidInput("split_paragraph 需要 at".into()))?
                as u64;
            if at > 40_000 {
                return Err(DocError::ScopeOutOfRange("分段位置超出上限".into()));
            }
            let expected = action
                .expected_text
                .clone()
                .or_else(|| selection.expected_text.clone());
            DocOpKind::DocxSplitParagraph {
                block_id,
                at,
                expected,
            }
        }
        "set_run_format" => {
            let block_id = docx_action_block(action, selection)?;
            let bold = action.font.as_ref().and_then(|f| f.bold);
            let italic = action.font.as_ref().and_then(|f| f.italic);
            let underline = action
                .font
                .as_ref()
                .and_then(|f| f.underline)
                .map(super::Underline::Flag);
            let color = action.font.as_ref().and_then(|f| f.color.clone());
            if bold.is_none() && italic.is_none() && underline.is_none() && color.is_none() {
                return Err(DocError::InvalidInput(
                    "set_run_format 需要至少一个字体属性".into(),
                ));
            }
            if let Some(color) = color.as_deref() {
                if color != "auto" {
                    validate_hex_color(color.trim_start_matches('#'))?;
                }
            }
            DocOpKind::SetRunFormat {
                block_id,
                bold,
                italic,
                underline,
                color,
            }
        }
        "set_paragraph_style" => {
            let block_id = docx_action_block(action, selection)?;
            let style = action
                .style
                .clone()
                .ok_or_else(|| DocError::InvalidInput("set_paragraph_style 需要 style".into()))?;
            if style.is_empty()
                || style.len() > 80
                || !style
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
            {
                return Err(DocError::InvalidInput("style 无效".into()));
            }
            DocOpKind::SetParagraphStyle { block_id, style }
        }
        "insert_paragraph" => {
            let after = action.after.clone();
            let before = action.before.clone();
            if after.is_some() == before.is_some() {
                return Err(DocError::InvalidInput(
                    "insert_paragraph 需要且只能指定 after 或 before".into(),
                ));
            }
            let text = action
                .text
                .clone()
                .ok_or_else(|| DocError::InvalidInput("insert_paragraph 需要 text".into()))?;
            validate_op_text(&text)?;
            if text.contains('\n') || text.contains('\t') {
                return Err(DocError::InputRejected(
                    "insert_paragraph 文本不能包含换行".into(),
                ));
            }
            if let Some(style) = action.style.as_deref() {
                if style.is_empty()
                    || style.len() > 80
                    || !style
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                {
                    return Err(DocError::InvalidInput("style 无效".into()));
                }
            }
            DocOpKind::InsertParagraph {
                after_block_id: after,
                before_block_id: before,
                text,
                style: action.style.clone(),
            }
        }
        "delete_paragraph" | "delete_block" => {
            let block_id = docx_action_block(action, selection)?;
            DocOpKind::DeleteParagraph { block_id }
        }
        "set_table_cell" => {
            let row = action
                .row
                .ok_or_else(|| DocError::InvalidInput("set_table_cell 需要 row".into()))?;
            let col = action
                .col
                .ok_or_else(|| DocError::InvalidInput("set_table_cell 需要 col".into()))?;
            let text = action
                .text
                .clone()
                .ok_or_else(|| DocError::InvalidInput("set_table_cell 需要 text".into()))?;
            validate_op_text(&text)?;
            DocOpKind::SetTableCell {
                table: action.table.unwrap_or(0),
                row,
                col,
                text,
            }
        }
        "replace_table_cell_runs" => {
            let block_id = docx_action_block(action, selection)?;
            let row = action
                .row
                .ok_or_else(|| DocError::InvalidInput("缺少 row".into()))?;
            let col = action
                .col
                .ok_or_else(|| DocError::InvalidInput("缺少 col".into()))?;
            let paras = action
                .paras
                .clone()
                .ok_or_else(|| DocError::InvalidInput("缺少 paras".into()))?;
            if paras.is_empty() || paras.len() > 20 {
                return Err(DocError::InputRejected("paras 数量须为 1..20".into()));
            }
            for para in &paras {
                validate_docx_runs_value(para)?;
            }
            DocOpKind::DocxTableCellRuns {
                block_id,
                row,
                col,
                paras,
            }
        }
        "table_edit" => {
            let block_id = docx_action_block(action, selection)?;
            let edit = action
                .edit
                .clone()
                .ok_or_else(|| DocError::InvalidInput("缺少 edit".into()))?;
            if !matches!(
                edit.as_str(),
                "insert_row" | "insert_column" | "delete_row" | "delete_column"
            ) {
                return Err(DocError::InputRejected("未知的表格编辑".into()));
            }
            DocOpKind::DocxTableRows {
                block_id,
                action: edit,
                index: action.row.or(action.col).unwrap_or(0),
                count: 1,
                table: action.table.unwrap_or(0),
            }
        }
        "replace_paragraph_list" => {
            let block_id = docx_action_block(action, selection)?;
            let list_kind = action.list_kind.clone();
            if let Some(kind) = list_kind.as_deref() {
                if !matches!(kind, "bullet" | "ordered") {
                    return Err(DocError::InputRejected(
                        "list_kind 必须是 bullet 或 ordered".into(),
                    ));
                }
            }
            DocOpKind::DocxParagraphList {
                block_id,
                list_kind,
                num_id: action.num_id.clone(),
                ilvl: action.ilvl.unwrap_or(0),
            }
        }
        other => {
            return Err(DocError::Unsupported(format!("选区协议不支持动作 {other}")));
        }
    };
    Ok(kind)
}

/// Per-cell before/after list for an XLSX candidate (from Rust's own
/// validation, not the engine's report).
fn xlsx_cells_meta(base: &[u8], candidate: &[u8], ops: &[DocOp]) -> Option<serde_json::Value> {
    if !ops
        .iter()
        .any(|op| super::xlsx_validate::is_xlsx_op(&op.kind))
    {
        return None;
    }
    let (_, affected, _) =
        super::xlsx_validate::validate_xlsx_candidate(base, candidate, ops).ok()?;
    let items: Vec<serde_json::Value> = affected
        .into_iter()
        .map(|(sheet, cell, before, after)| {
            serde_json::json!({
                "sheet": sheet, "cell": cell, "before": before, "after": after,
                "changed": before != after,
            })
        })
        .collect();
    Some(serde_json::Value::Array(items))
}

/// Build the allow-listed `xlsx.cjs applyCells` action from a verified op.
/// Row/column are converted from display A1 to 0-based exactly once, here;
/// sheet locators are resolved to the stored sheet name from the base bytes.
pub(crate) fn xlsx_action_for(
    base: &[u8],
    kind: &DocOpKind,
) -> Result<serde_json::Value, DocError> {
    let mut edits: Vec<serde_json::Value> = Vec::new();
    let mut sheet_value: Option<String> = None;
    let mut push_edit = |sheet: &SheetRef, edit: &CellEdit| -> Result<(), DocError> {
        let (sheet_name, _) = super::xlsx_validate::resolve_sheet(base, sheet)?;
        if let Some(existing) = &sheet_value {
            if existing != &sheet_name {
                return Err(DocError::InvalidInput(
                    "一次 apply_cells 只能修改一个工作表".into(),
                ));
            }
        } else {
            sheet_value = Some(sheet_name);
        }
        let pos = super::xlsx_validate::parse_a1(&edit.cell)?;
        let mut obj = serde_json::Map::new();
        obj.insert("row".into(), serde_json::json!(pos.row - 1));
        obj.insert("column".into(), serde_json::json!(pos.col - 1));
        let writes = edit.writes_value();
        obj.insert("writeValue".into(), serde_json::json!(writes));
        if writes {
            if let Some(formula) = &edit.formula {
                obj.insert("kind".into(), serde_json::json!("formula"));
                obj.insert("formula".into(), serde_json::json!(formula.trim()));
            } else if edit.blank {
                obj.insert("kind".into(), serde_json::json!("blank"));
            } else {
                obj.insert("kind".into(), serde_json::json!("value"));
                if let Some(value) = &edit.value {
                    obj.insert(
                        "value".into(),
                        serde_json::to_value(value).unwrap_or(serde_json::Value::Null),
                    );
                }
            }
        }
        if edit.has_style() {
            if let Some(style) = &edit.style {
                if !style.is_empty() {
                    obj.insert(
                        "style".into(),
                        serde_json::to_value(style).unwrap_or(serde_json::Value::Null),
                    );
                }
            }
            if edit.style_reset {
                obj.insert("styleReset".into(), serde_json::json!(true));
            }
        }
        edits.push(serde_json::Value::Object(obj));
        Ok(())
    };
    match kind {
        DocOpKind::SetCell { sheet, cell, value } => {
            let edit = CellEdit {
                cell: cell.clone(),
                value: Some(value.clone()),
                ..CellEdit::default()
            };
            push_edit(sheet, &edit)?;
        }
        DocOpKind::SetFormula {
            sheet,
            cell,
            formula,
        } => {
            let edit = CellEdit {
                cell: cell.clone(),
                formula: Some(formula.clone()),
                ..CellEdit::default()
            };
            push_edit(sheet, &edit)?;
        }
        DocOpKind::ApplyCells { sheet, edits: list } => {
            for edit in list {
                let target = edit.sheet.as_ref().unwrap_or(sheet);
                push_edit(target, edit)?;
            }
        }
        other => {
            return Err(DocError::Unsupported(format!(
                "受限 Node 引擎不支持该 XLSX 动作: {}",
                op_kind_name(other)
            )));
        }
    }
    let sheet = sheet_value.ok_or_else(|| DocError::InvalidInput("缺少目标工作表".into()))?;
    Ok(serde_json::json!({
        "action": "applyCells",
        "sheet": sheet,
        "edits": edits,
    }))
}

/// Validate a single DOCX Node action against the base bytes: block id lookup,
/// anchor epoch (content fingerprint / expected_text) and range bounds. An
/// outdated or ambiguous anchor is rejected; never a fuzzy overwrite.
pub(crate) fn docx_validate_action(
    base: &[u8],
    action: &serde_json::Value,
) -> Result<(), DocError> {
    let name = action.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let _ = base;
    // Structural shape only: block ids were already resolved to docxIndex by
    // docx_action_for against the base bytes, and ranges were checked there
    // with expected_text + grapheme boundaries.
    let docx_index = action.get("docxIndex").and_then(|v| v.as_u64());
    match name {
        "replaceRange" | "formatRange" | "splitParagraph" => {
            let _ =
                docx_index.ok_or_else(|| DocError::InputRejected("动作缺少 docxIndex".into()))?;
            let start = action
                .get("start")
                .or_else(|| action.get("at"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let end = action.get("end").and_then(|v| v.as_u64()).unwrap_or(start);
            if end < start || end - start > MAX_SELECTION_TEXT_CHARS as u64 {
                return Err(DocError::ScopeOutOfRange("字符区间无效或过大".into()));
            }
            if action.get("expected").and_then(|v| v.as_str()).is_none() {
                return Err(DocError::ScopeOutOfRange(
                    "范围动作缺少 expected_text".into(),
                ));
            }
        }
        "setStyle"
        | "replaceRuns"
        | "deleteParagraph"
        | "imageSize"
        | "replaceTableCellRuns"
        | "tableEdit"
        | "setList" => {
            let _ =
                docx_index.ok_or_else(|| DocError::InputRejected("动作缺少 docxIndex".into()))?;
        }
        "mergeParagraphs" => {
            let into = action
                .get("into")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| DocError::InputRejected("缺少 into".into()))?;
            let from =
                docx_index.ok_or_else(|| DocError::InputRejected("动作缺少 docxIndex".into()))?;
            if into >= from {
                return Err(DocError::InputRejected("只能合并到前一段落".into()));
            }
        }
        "insertParagraph" => {
            let after = action.get("after").and_then(|v| v.as_u64());
            let before = action.get("before").and_then(|v| v.as_u64());
            if after.is_some() == before.is_some() {
                return Err(DocError::InputRejected(
                    "insertParagraph 需要且只能指定 before 或 after".into(),
                ));
            }
        }
        "setTableCell" => {
            let _ =
                docx_index.ok_or_else(|| DocError::InputRejected("动作缺少 docxIndex".into()))?;
        }
        other => {
            return Err(DocError::Unsupported(format!(
                "DOCX Node 校验不支持的动作: {other}"
            )));
        }
    }
    Ok(())
}

/// Character boundary guard: offsets must not split a combining mark or emoji
/// ZWJ/VS16 sequence. Operates on the UTF-16 offsets already validated to land
/// on Rust char boundaries.
fn check_grapheme_boundary(text: &str, offset: u64) -> Result<(), DocError> {
    let prefix = utf16_slice(text, 0, offset)
        .ok_or_else(|| DocError::ScopeOutOfRange("字符区间切在代理对中间".into()))?;
    let Some(ch) = prefix.chars().last() else {
        return Ok(());
    };
    let next = text[prefix.len()..].chars().next();
    fn combining(c: char) -> bool {
        matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
            || c == '\u{200D}'
            || c == '\u{FE0F}'
            || c == '\u{FE0E}'
    }
    if combining(ch) || next.is_some_and(combining) {
        return Err(DocError::ScopeOutOfRange(
            "字符区间切在组合字符/emoji 序列中间".into(),
        ));
    }
    Ok(())
}

fn check_docx_range_anchor(
    text: &str,
    start: u64,
    end: u64,
    expected: &Option<String>,
) -> Result<String, DocError> {
    let slice = utf16_slice(text, start, end)
        .ok_or_else(|| DocError::ScopeOutOfRange("字符区间越界或切在 emoji 代理对中间".into()))?;
    check_grapheme_boundary(text, start)?;
    check_grapheme_boundary(text, end)?;
    match expected {
        Some(value) if value == slice || hex_digest(value.as_bytes()) == slice => {
            Ok(slice.to_owned())
        }
        Some(_) => Err(DocError::ScopeOutOfRange(
            "选区文本已变化（expected_text 校验失败，锚点已过期）".into(),
        )),
        None => Err(DocError::ScopeOutOfRange(
            "范围动作缺少 expected_text（无法校验锚点）".into(),
        )),
    }
}

/// Build the allow-listed `docx.cjs` action from a DOCX Node op. Block ids and
/// ranges are validated against the base bytes, so stale anchors are rejected.
pub(crate) fn docx_action_for(
    base: &[u8],
    kind: &DocOpKind,
) -> Result<serde_json::Value, DocError> {
    let loc = |block_id: &str| -> Result<(usize, String), DocError> {
        super::docx_validate::block_location(base, block_id)
    };
    let value = match kind {
        DocOpKind::DocxReplaceRange {
            block_id,
            start,
            end,
            expected,
            replacement,
            bold,
            italic,
            underline,
            color,
        } => {
            let (docx_index, text) = loc(block_id)?;
            let slice = check_docx_range_anchor(&text, *start, *end, expected)?;
            let mut format = serde_json::Map::new();
            if let Some(v) = bold {
                format.insert("bold".into(), serde_json::json!(v));
            }
            if let Some(v) = italic {
                format.insert("italic".into(), serde_json::json!(v));
            }
            if let Some(v) = underline {
                format.insert("underline".into(), serde_json::json!(v));
            }
            if let Some(v) = color {
                let c = v.trim_start_matches('#').to_ascii_uppercase();
                format.insert(
                    "color".into(),
                    serde_json::json!(if c == "AUTO" { "auto".to_string() } else { c }),
                );
            }
            let mut obj = serde_json::json!({
                "action": "replaceRange",
                "docxIndex": docx_index,
                "start": start,
                "end": end,
                "expected": slice,
                "replacement": replacement,
            });
            if !format.is_empty() {
                obj["format"] = serde_json::Value::Object(format);
            }
            obj
        }
        DocOpKind::DocxFormatRange {
            block_id,
            start,
            end,
            expected,
            bold,
            italic,
            underline,
            color,
        } => {
            let (docx_index, text) = loc(block_id)?;
            let slice = check_docx_range_anchor(&text, *start, *end, expected)?;
            let mut format = serde_json::Map::new();
            if let Some(v) = bold {
                format.insert("bold".into(), serde_json::json!(v));
            }
            if let Some(v) = italic {
                format.insert("italic".into(), serde_json::json!(v));
            }
            if let Some(v) = underline {
                format.insert("underline".into(), serde_json::json!(v));
            }
            if let Some(v) = color {
                let c = v.trim_start_matches('#').to_ascii_uppercase();
                format.insert(
                    "color".into(),
                    serde_json::json!(if c == "AUTO" { "auto".to_string() } else { c }),
                );
            }
            serde_json::json!({
                "action": "formatRange",
                "docxIndex": docx_index,
                "start": start,
                "end": end,
                "expected": slice,
                "format": serde_json::Value::Object(format),
            })
        }
        DocOpKind::DocxSetRuns {
            block_id,
            runs,
            style,
            paragraph_type,
            list,
        } => {
            let (docx_index, _) = loc(block_id)?;
            let mut obj = serde_json::json!({
                "action": "replaceRuns",
                "docxIndex": docx_index,
                "runs": runs,
            });
            if let Some(style) = style {
                obj["style"] = serde_json::json!(style);
            }
            if let Some(kind) = paragraph_type {
                obj["type"] = serde_json::json!(kind);
            }
            if let Some(list) = list {
                let kind = list.get("kind").and_then(|v| v.as_str());
                let num = list.get("numId").and_then(|v| v.as_str());
                if kind.is_some() || num.is_some() {
                    let (Some(kind), Some(num)) = (kind, num) else {
                        return Err(DocError::InvalidInput("list 需要 kind 与 numId".into()));
                    };
                    if !matches!(kind, "bullet" | "ordered") {
                        return Err(DocError::InvalidInput("list.kind 无效".into()));
                    }
                    if num.is_empty()
                        || num.len() > 20
                        || !num.chars().all(|c| c.is_ascii_alphanumeric())
                    {
                        return Err(DocError::InvalidInput("list.numId 无效".into()));
                    }
                    let ilvl = list.get("ilvl").and_then(|v| v.as_u64()).unwrap_or(0);
                    obj["list"] = serde_json::json!({ "kind": kind, "numId": num, "ilvl": ilvl });
                }
            }
            obj
        }
        DocOpKind::SetParagraphStyle { block_id, style } => {
            let (docx_index, _) = loc(block_id)?;
            serde_json::json!({ "action": "setStyle", "docxIndex": docx_index, "style": style })
        }
        DocOpKind::SetRunFormat {
            block_id,
            bold,
            italic,
            underline,
            color,
        } => {
            let (docx_index, text) = loc(block_id)?;
            let len = text.encode_utf16().count() as u64;
            let mut format = serde_json::Map::new();
            if let Some(v) = bold {
                format.insert("bold".into(), serde_json::json!(v));
            }
            if let Some(v) = italic {
                format.insert("italic".into(), serde_json::json!(v));
            }
            if let Some(v) = underline {
                format.insert(
                    "underline".into(),
                    serde_json::json!(v == &super::Underline::Flag(true)),
                );
            }
            if let Some(v) = color {
                let c = v.trim_start_matches('#').to_ascii_uppercase();
                format.insert(
                    "color".into(),
                    serde_json::json!(if c == "AUTO" { "auto".to_string() } else { c }),
                );
            }
            serde_json::json!({
                "action": "formatRange",
                "docxIndex": docx_index,
                "start": 0,
                "end": len,
                "expected": text,
                "format": serde_json::Value::Object(format),
            })
        }
        DocOpKind::SetTableCell {
            table,
            row,
            col,
            text,
        } => {
            let tables: Vec<usize> = super::docx_validate::body_elements(
                &String::from_utf8(
                    super::docx_validate::read_part(base, "word/document.xml")?
                        .ok_or_else(|| DocError::InvalidInput("缺少 word/document.xml".into()))?,
                )
                .map_err(|_| DocError::InvalidInput("document.xml 不是 UTF-8".into()))?,
            )?
            .into_iter()
            .filter(|e| e.name == "tbl")
            .map(|e| e.index)
            .collect();
            let docx_index = *tables
                .get(*table)
                .ok_or_else(|| DocError::InvalidInput(format!("表格 {table} 不存在")))?;
            serde_json::json!({
                "action": "setTableCell",
                "docxIndex": docx_index,
                "row": row,
                "col": col,
                "paras": [text],
            })
        }
        DocOpKind::DocxMergeParagraphs {
            into_block_id,
            block_id,
        } => {
            let (into, _) = loc(into_block_id)?;
            let (from, _) = loc(block_id)?;
            serde_json::json!({
                "action": "mergeParagraphs",
                "into": into,
                "docxIndex": from,
            })
        }
        DocOpKind::DocxSplitParagraph {
            block_id,
            at,
            expected,
        } => {
            let (docx_index, text) = loc(block_id)?;
            if let Some(expected) = expected {
                if expected != &text && hex_digest(expected.as_bytes()) != text {
                    return Err(DocError::ScopeOutOfRange(
                        "选区段落内容已变化（expected_text 校验失败）".into(),
                    ));
                }
            }
            let _slice = utf16_slice(&text, 0, *at)
                .ok_or_else(|| DocError::ScopeOutOfRange("分段位置切在代理对中间".into()))?;
            check_grapheme_boundary(&text, *at)?;
            serde_json::json!({
                "action": "splitParagraph",
                "docxIndex": docx_index,
                "at": at,
                "expected": text,
            })
        }
        DocOpKind::DocxImageSize {
            block_id,
            width_px,
            height_px,
        } => {
            let (docx_index, _) = loc(block_id)?;
            serde_json::json!({
                "action": "imageSize",
                "docxIndex": docx_index,
                "widthPx": width_px,
                "heightPx": height_px,
            })
        }
        DocOpKind::DocxTableCellRuns {
            block_id,
            row,
            col,
            paras,
        } => {
            let (docx_index, _) = loc(block_id)?;
            serde_json::json!({
                "action": "replaceTableCellRuns",
                "docxIndex": docx_index,
                "row": row,
                "col": col,
                "paras": paras,
            })
        }
        DocOpKind::DocxTableRows {
            block_id,
            action,
            index,
            ..
        } => {
            let (docx_index, _) = loc(block_id)?;
            serde_json::json!({
                "action": "tableEdit",
                "docxIndex": docx_index,
                "edit": action,
                "index": index,
            })
        }
        DocOpKind::DocxParagraphList {
            block_id,
            list_kind,
            num_id,
            ilvl,
        } => {
            let (docx_index, _) = loc(block_id)?;
            let mut obj = serde_json::json!({
                "action": "setList",
                "docxIndex": docx_index,
                "ilvl": ilvl,
            });
            if let Some(kind) = list_kind {
                obj["kind"] = serde_json::json!(kind);
                obj["numId"] = serde_json::json!(num_id.clone().unwrap_or_else(|| "100".into()));
            }
            obj
        }
        DocOpKind::InsertParagraph {
            after_block_id,
            before_block_id,
            text,
            style,
        } => {
            let mut obj = serde_json::json!({
                "action": "insertParagraph",
                "text": text,
                "style": style.clone().unwrap_or_else(|| "Normal".into()),
            });
            if let Some(after) = after_block_id {
                let (index, _) = loc(after)?;
                obj["after"] = serde_json::json!(index);
            } else if let Some(before) = before_block_id {
                let (index, _) = loc(before)?;
                obj["before"] = serde_json::json!(index);
            } else {
                return Err(DocError::InvalidInput("insert_paragraph 缺少锚点".into()));
            }
            obj
        }
        DocOpKind::DeleteParagraph { block_id } => {
            let (docx_index, _) = loc(block_id)?;
            serde_json::json!({ "action": "deleteParagraph", "docxIndex": docx_index })
        }
        other => {
            return Err(DocError::Unsupported(format!(
                "受限 Node 引擎不支持该 DOCX 动作: {}",
                op_kind_name(other)
            )));
        }
    };
    Ok(value)
}

impl DocumentStore {
    pub fn with_engine(mut self, engine: std::sync::Arc<dyn NodeEngine>) -> Self {
        self.engine = Some(engine);
        self
    }

    /// Run a controlled transaction atomically: one prepare (short lock,
    /// validate + copy, compute outside the lock, independent Rust validation,
    /// re-lock and store candidate) followed by one idempotent commit.
    pub async fn transaction(
        &self,
        doc_id: &str,
        request: TxnRequest,
    ) -> Result<CommitResult, DocError> {
        if request.ops.is_empty() && request.actions.is_empty() {
            return Err(DocError::InvalidInput("ops 不能为空".into()));
        }
        let client_id = request.client_id.clone();
        let prepared = self.prepare_candidate(doc_id, request).await?;
        if prepared.replayed {
            return Ok(CommitResult {
                snapshot: prepared.snapshot,
                result: prepared.candidate,
                replayed: true,
            });
        }
        let op_id = prepared.candidate.op_id.clone();
        self.commit_candidate(doc_id, &op_id, client_id.as_deref())
    }

    /// Prepare a candidate (validate + compute outside the lock) and store it.
    pub async fn prepare_candidate(
        &self,
        doc_id: &str,
        request: TxnRequest,
    ) -> Result<PreparedResult, DocError> {
        if request.ops.is_empty() && request.actions.is_empty() {
            return Err(DocError::InvalidInput("ops 不能为空".into()));
        }
        let handle = self.handle(doc_id)?;
        let client_id = request.client_id.clone();
        let source = request.source.clone().unwrap_or_else(|| "user".into());
        // --- short lock: validate and copy ---
        let captured = {
            let mut session = Self::lock_session(&handle)?;
            let now = now_ms();
            if let Some(reason) = session.effective_switches().read_only_reason {
                return Err(DocError::ReadOnly(reason.message));
            }
            let lease = self.check_owner(&session, client_id.as_deref(), now)?;
            let backend = request.backend.unwrap_or(session.backend);
            if backend != session.backend {
                return Err(DocError::ReadOnly(format!(
                    "会话写入后端已锁定为 {}，不能切换到 {}",
                    session.backend.as_str(),
                    backend.as_str()
                )));
            }
            if backend == WriteBackend::Rust
                && let (false, Some(reason)) = self.switches.legacy_write_allowed(session.format)
            {
                return Err(DocError::ReadOnly(reason));
            }
            if backend == WriteBackend::Node
                && let (false, Some(reason)) =
                    self.switches.node_write_allowed(session.format, true)
            {
                return Err(DocError::Unsupported(reason));
            }
            let mut ops = request.ops.clone();
            if ops.is_empty() {
                let selection = request.selection.clone().unwrap_or_default();
                for (index, action) in request.actions.iter().enumerate() {
                    let kind = selection_action_to_kind(
                        session.format,
                        backend,
                        &selection,
                        action,
                        request.allowed_ops.as_deref(),
                    )?;
                    ops.push(DocOp {
                        op_id: action
                            .op_id
                            .clone()
                            .filter(|id| !id.trim().is_empty())
                            .unwrap_or_else(|| format!("sel-{}", index + 1)),
                        base_revision: action
                            .base_revision
                            .clone()
                            .or_else(|| request.base_revision.clone())
                            .unwrap_or_else(|| session.view_revision.clone()),
                        actor: if source == "agent" || source == "ai" {
                            Actor::Agent {
                                task: None,
                                turn: None,
                            }
                        } else {
                            Actor::default()
                        },
                        timestamp: 0,
                        kind,
                    });
                }
            }
            if ops.is_empty() {
                return Err(DocError::InvalidInput("ops 不能为空".into()));
            }
            if session.format == DocumentFormat::Docx && backend == WriteBackend::Node {
                for op in &mut ops {
                    if !op.op_id.starts_with("docx:") {
                        op.op_id = format!("docx:{}", op.op_id);
                    }
                }
            }
            let mut ids = BTreeSet::new();
            for op in &mut ops {
                if op.op_id.trim().is_empty() {
                    return Err(DocError::InvalidInput("op_id 不能为空".into()));
                }
                if op.op_id.len() > 128 {
                    return Err(DocError::InvalidInput("op_id 过长".into()));
                }
                if !ids.insert(op.op_id.clone()) {
                    return Err(DocError::InvalidInput(format!(
                        "同一请求中 op_id 重复: {}",
                        op.op_id
                    )));
                }
                if op.timestamp == 0 {
                    op.timestamp = now;
                }
            }
            // Idempotent replay: every op id was already applied. Checked before
            // base_revision so retrying with the original base succeeds.
            let seen_count = ops
                .iter()
                .filter(|op| {
                    session.seen_ops.contains(&op.op_id)
                        || session.committed_results.contains_key(&op.op_id)
                })
                .count();
            if seen_count > 0 && seen_count < ops.len() {
                return Err(DocError::InputRejected(
                    "请求中部分 op_id 已应用，请整批重试或更换全部 op_id".into(),
                ));
            }
            let replay = seen_count == ops.len();
            if !replay {
                for (index, op) in ops.iter().enumerate() {
                    if index == 0 {
                        if op.base_revision.is_empty() {
                            return Err(DocError::InvalidInput("base_revision 不能为空".into()));
                        }
                        if op.base_revision != session.view_revision {
                            return Err(DocError::RevisionMismatch {
                                doc_id: session.doc_id.clone(),
                                expected: session.view_revision.clone(),
                                actual: op.base_revision.clone(),
                            });
                        }
                    }
                }
            }
            if let Some(expected) = request.expected_digest.as_deref() {
                // For single-op selection requests the expected digest may be
                // of the selected object; full-view comparison is handled in
                // scope checking. Otherwise it must match the view revision.
                if request.selection.is_none() && !replay && expected != session.view_revision {
                    return Err(DocError::InputRejected(
                        "expected_digest 与当前视图版本不一致".into(),
                    ));
                }
            }
            if let Some(allowed) = request.allowed_ops.as_ref() {
                for op in ops.iter().filter(|_| !replay) {
                    let name = op_kind_name(&op.kind);
                    if !allowed.iter().any(|item| item == name) {
                        return Err(DocError::InputRejected(format!(
                            "操作 {name} 不在 allowed_ops 列表中"
                        )));
                    }
                }
            }
            for op in &ops {
                if replay {
                    break;
                }
                let name = op_kind_name(&op.kind);
                if let Err(reason) = support(session.format, backend, name) {
                    return Err(DocError::Unsupported(format!(
                        "后端 {} 不支持 {name}: {reason}",
                        backend.as_str()
                    )));
                }
                if matches!(
                    op.kind,
                    DocOpKind::ReplaceText { .. } | DocOpKind::ReplaceOfficeBlocks { .. }
                ) && request.selection.is_some()
                {
                    return Err(DocError::InputRejected(
                        "该操作不接受选区协议（需要结构化动作）".into(),
                    ));
                }
                if let Some(selection) = request.selection.as_ref() {
                    check_scope(
                        session.format,
                        &session.path,
                        &session.view,
                        selection,
                        &op.kind,
                        request.expected_digest.as_deref(),
                    )?;
                }
            }
            self.commit_owner(&mut session, lease.clone(), client_id.is_some());
            if replay {
                let snapshot = session.snapshot(client_id.as_deref(), now);
                let summary = if let Some(existing) = session.committed_results.get(&ops[0].op_id) {
                    let mut summary = existing.clone();
                    summary.replay = true;
                    summary.expired = false;
                    summary
                } else {
                    CandidateSummary {
                        op_id: ops[0].op_id.clone(),
                        base_revision: ops[0].base_revision.clone(),
                        candidate_revision: snapshot.view_revision.clone(),
                        candidate_digest: snapshot.view_revision.clone(),
                        expires_at: 0,
                        created_at: now,
                        source,
                        actor: ops[0].actor.clone(),
                        backend,
                        ops: ops.clone(),
                        selection: request.selection.clone(),
                        allowed_ops: Vec::new(),
                        affected: Vec::new(),
                        diff: CandidateDiff::default(),
                        scope: Some(ScopeCheck {
                            ok: true,
                            reason: None,
                        }),
                        expired: false,
                        replay: true,
                        formulas: None,
                        engine: None,
                        cells: None,
                    }
                };
                return Ok(PreparedResult {
                    candidate: summary,
                    snapshot,
                    replayed: true,
                });
            }
            (
                session.format,
                session.path.clone(),
                session.view_revision.clone(),
                session.view.clone(),
                backend,
                ops,
                source,
                now,
                lease.clone(),
            )
        };
        let (format, path, base_revision, base_bytes, backend, mut ops, source, now, _lease) =
            captured;
        // The restricted Node engine runs one allow-listed action per copy and
        // Rust verification is written against the base view, so a Node batch
        // must be exactly one op (callers send one request per action anyway).
        if backend == WriteBackend::Node && ops.is_empty() {
            return Err(DocError::InvalidInput("事务不能为空".into()));
        }
        // Word continuous editing merges a burst of typing into one atomic
        // version; docx_validate::validate_docx_candidate re-checks the final
        // candidate against EVERY requested op against the original base.
        // PPT/XLSX batches keep the strict single-action engine contract.
        if backend == WriteBackend::Node && format != DocumentFormat::Docx && ops.len() != 1 {
            return Err(DocError::InvalidInput(
                "受限 Node 引擎一次事务只接受一个动作".into(),
            ));
        }
        // Chain later ops in a multi-op batch from the previous computed view.
        let mut candidate_bytes = base_bytes.clone();
        let mut revision_chain = base_revision.clone();
        let mut engine_meta: Option<serde_json::Value> = None;
        for (index, op) in ops.iter_mut().enumerate() {
            if index > 0 {
                if op.base_revision.is_empty() {
                    op.base_revision = revision_chain.clone();
                } else if op.base_revision != revision_chain {
                    return Err(DocError::RevisionMismatch {
                        doc_id: doc_id.to_string(),
                        expected: revision_chain.clone(),
                        actual: op.base_revision.clone(),
                    });
                }
            }
            candidate_bytes = if backend == WriteBackend::Node && format == DocumentFormat::Docx {
                let engine = self.engine.as_ref().ok_or_else(|| {
                    DocError::Unsupported("运行时缺失：未配置受限 Node 引擎".into())
                })?;
                let status = engine.status();
                if !status.available {
                    return Err(DocError::Unsupported(format!(
                        "运行时缺失：{}",
                        status
                            .reason
                            .unwrap_or_else(|| "受限 Node 引擎不可用".into())
                    )));
                }
                let action = docx_action_for(&candidate_bytes, &op.kind)?;
                docx_validate_action(&candidate_bytes, &action)?;
                let selection_digest = request
                    .expected_digest
                    .clone()
                    .unwrap_or_else(|| base_revision.clone());
                let outcome = engine
                    .apply(NodeEngineRequest {
                        bytes: candidate_bytes,
                        op: op_kind_name(&op.kind).to_string(),
                        selection: request.selection.clone().unwrap_or_default(),
                        text: String::new(),
                        selection_digest,
                        action,
                    })
                    .await?;
                engine_meta = Some(outcome.meta);
                outcome.bytes
            } else if backend == WriteBackend::Node && format == DocumentFormat::Xlsx {
                let sel = request.selection.clone().unwrap_or_default();
                let engine = self.engine.as_ref().ok_or_else(|| {
                    DocError::Unsupported("运行时缺失：未配置受限 Node 引擎".into())
                })?;
                let status = engine.status();
                if !status.available {
                    return Err(DocError::Unsupported(format!(
                        "运行时缺失：{}",
                        status
                            .reason
                            .unwrap_or_else(|| "受限 Node 引擎不可用".into())
                    )));
                }
                let action = xlsx_action_for(&candidate_bytes, &op.kind)?;
                let selection_digest = request
                    .expected_digest
                    .clone()
                    .unwrap_or_else(|| base_revision.clone());
                let outcome = engine
                    .apply(NodeEngineRequest {
                        bytes: candidate_bytes,
                        op: op_kind_name(&op.kind).to_string(),
                        selection: sel,
                        text: String::new(),
                        selection_digest,
                        action,
                    })
                    .await?;
                // Engine metadata (formula state, gateway diff) is display-only;
                // Rust re-validates the candidate bytes independently below.
                engine_meta = Some(outcome.meta);
                outcome.bytes
            } else if backend == WriteBackend::Node {
                let mut sel = request.selection.clone().unwrap_or_default();
                // The Node engine request always carries the concrete deck
                // location (1-based slide part number); build the allow-listed
                // action JSON from the verified op only.
                let action_for_engine =
                    |action: &str, slide: u32, extra: serde_json::Value| -> serde_json::Value {
                        let mut obj = serde_json::Map::new();
                        obj.insert("action".into(), serde_json::Value::String(action.into()));
                        obj.insert("slide".into(), serde_json::json!(slide));
                        if let Some(extra) = extra.as_object() {
                            for (k, v) in extra {
                                obj.insert(k.clone(), v.clone());
                            }
                        }
                        serde_json::Value::Object(obj)
                    };
                let resolve_target =
                    |slide: u32,
                     shape: &Option<String>,
                     shape_id: &Option<u32>,
                     creation_id: &Option<String>,
                     sel: &mut Selection|
                     -> Result<(Option<u32>, Option<String>), DocError> {
                        let blocks = office::process(&candidate_bytes, &path, &[])
                            .map_err(|e| DocError::InputRejected(e.to_string()))?
                            .1;
                        let mut shape_id_now = *shape_id;
                        let mut shape_now = shape.clone();
                        let mut creation_now =
                            creation_id.clone().or_else(|| sel.creation_id.clone());
                        if shape_id_now.is_none() || creation_now.is_none() {
                            if let Some(block) =
                                find_pptx_block(&blocks, slide, &shape_now, shape_id_now)
                            {
                                if shape_id_now.is_none() {
                                    shape_id_now = block.shape_id;
                                }
                                if shape_now.is_none() {
                                    shape_now = block.shape.clone();
                                }
                                if creation_now.is_none() {
                                    creation_now = block.creation_id.clone();
                                }
                            } else if let Some(cid) = creation_now.as_deref() {
                                // Selection identity wins: find its current shape id.
                                let hex: String = cid
                                    .chars()
                                    .filter(|c| c.is_ascii_hexdigit())
                                    .collect::<String>()
                                    .to_ascii_lowercase();
                                if let Some(block) = blocks.iter().find(|b| {
                                    b.slide == Some(slide)
                                        && b.creation_id.as_deref().is_some_and(|other| {
                                            other
                                                .chars()
                                                .filter(|c| c.is_ascii_hexdigit())
                                                .collect::<String>()
                                                .to_ascii_lowercase()
                                                .contains(&hex)
                                        })
                                }) {
                                    shape_id_now = block.shape_id;
                                    shape_now = block.shape.clone();
                                }
                            }
                        }
                        if let Some(cid) = creation_now.as_deref() {
                            let first: String = cid
                                .chars()
                                .filter(|c| c.is_ascii_hexdigit())
                                .take(8)
                                .collect::<String>()
                                .to_ascii_lowercase();
                            if first.len() == 8 {
                                sel.creation_id = Some(cid.to_owned());
                                sel.shape_id = shape_id_now;
                                sel.shape = shape_now.clone();
                                return Ok((shape_id_now, Some(format!("e_{first}"))));
                            }
                        }
                        sel.creation_id = None;
                        sel.shape_id = shape_id_now;
                        sel.shape = shape_now.clone();
                        Ok((shape_id_now, shape_id_now.map(|id| format!("e_{id}"))))
                    };
                let (op_name, text, action): (String, String, serde_json::Value) = match &op.kind {
                    DocOpKind::SetShapeText {
                        slide,
                        shape,
                        shape_id,
                        text,
                        creation_id,
                    } => {
                        sel.slide.get_or_insert(*slide);
                        let (sid, reference) =
                            resolve_target(*slide, shape, shape_id, creation_id, &mut sel)?;
                        let reference = reference.ok_or_else(|| {
                            DocError::InputRejected(
                                "无法解析选区形状 id（需要 shape、shape_id 或 creation_id）".into(),
                            )
                        })?;
                        if sid.is_none() {
                            return Err(DocError::InputRejected(
                                "无法解析选区形状 id（需要 shape 或 shape_id）".into(),
                            ));
                        }
                        let mut extra = serde_json::Map::new();
                        extra.insert("text".into(), serde_json::json!(text));
                        if reference.starts_with("e_") {
                            // e_xxxxxxxx (creationId-derived) or e_<shapeId>: both
                            // accepted by slides.cjs; send both refs to disambiguate.
                            extra.insert("durable".into(), serde_json::json!(reference));
                        }
                        (
                            op_kind_name(&op.kind).to_string(),
                            text.clone(),
                            action_for_engine("setText", *slide, serde_json::Value::Object(extra)),
                        )
                    }
                    DocOpKind::SetShapeRuns {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        paragraphs,
                    } => {
                        sel.slide.get_or_insert(*slide);
                        let (sid, reference) =
                            resolve_target(*slide, shape, shape_id, creation_id, &mut sel)?;
                        let reference = reference.ok_or_else(|| {
                            DocError::InputRejected(
                                "无法解析选区形状 id（需要 shape、shape_id 或 creation_id）".into(),
                            )
                        })?;
                        if sid.is_none() {
                            return Err(DocError::InputRejected(
                                "无法解析选区形状 id（需要 shape 或 shape_id）".into(),
                            ));
                        }
                        let mut extra = serde_json::Map::new();
                        extra.insert("durable".into(), serde_json::json!(reference));
                        extra.insert(
                            "paragraphs".into(),
                            serde_json::Value::Array(paragraphs.clone()),
                        );
                        let plain: String = paragraphs
                            .iter()
                            .map(|p| {
                                p.get("runs")
                                    .and_then(|r| r.as_array())
                                    .map(|runs| {
                                        runs.iter()
                                            .filter_map(|r| r.get("text").and_then(|t| t.as_str()))
                                            .collect::<String>()
                                    })
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        (
                            op_kind_name(&op.kind).to_string(),
                            plain,
                            action_for_engine("setText", *slide, serde_json::Value::Object(extra)),
                        )
                    }
                    DocOpKind::SetTransform {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        x,
                        y,
                        cx,
                        cy,
                        rot_deg,
                    } => {
                        sel.slide.get_or_insert(*slide);
                        let (_, reference) =
                            resolve_target(*slide, shape, shape_id, creation_id, &mut sel)?;
                        let reference = reference
                            .ok_or_else(|| DocError::InputRejected("无法解析选区形状 id".into()))?;
                        let mut extra = serde_json::Map::new();
                        extra.insert("durable".into(), serde_json::json!(reference));
                        extra.insert(
                            "box".into(),
                            serde_json::json!({"x": x, "y": y, "cx": cx, "cy": cy}),
                        );
                        if let Some(deg) = rot_deg {
                            extra.insert("rotDeg".into(), serde_json::json!(deg));
                        }
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine(
                                "setTransform",
                                *slide,
                                serde_json::Value::Object(extra),
                            ),
                        )
                    }
                    DocOpKind::SetFont {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        font_size_pt,
                        bold,
                        italic,
                        underline,
                        color,
                        font_family,
                    } => {
                        sel.slide.get_or_insert(*slide);
                        let (_, reference) =
                            resolve_target(*slide, shape, shape_id, creation_id, &mut sel)?;
                        let reference = reference
                            .ok_or_else(|| DocError::InputRejected("无法解析选区形状 id".into()))?;
                        let mut font = serde_json::Map::new();
                        if let Some(v) = font_size_pt {
                            font.insert("fontSizePt".into(), serde_json::json!(v));
                        }
                        if let Some(v) = bold {
                            font.insert("bold".into(), serde_json::json!(v));
                        }
                        if let Some(v) = italic {
                            font.insert("italic".into(), serde_json::json!(v));
                        }
                        if let Some(v) = underline {
                            font.insert("underline".into(), serde_json::json!(v));
                        }
                        if let Some(v) = color {
                            font.insert(
                                "color".into(),
                                serde_json::json!(if v.starts_with('#') {
                                    v.clone()
                                } else {
                                    format!("#{v}")
                                }),
                            );
                        }
                        if let Some(v) = font_family {
                            font.insert("fontFamily".into(), serde_json::json!(v));
                        }
                        let mut extra = serde_json::Map::new();
                        extra.insert("durable".into(), serde_json::json!(reference));
                        extra.insert("font".into(), serde_json::Value::Object(font));
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine("setFont", *slide, serde_json::Value::Object(extra)),
                        )
                    }
                    DocOpKind::ReorderElement {
                        slide,
                        shape,
                        shape_id,
                        creation_id,
                        dir,
                    } => {
                        sel.slide.get_or_insert(*slide);
                        let (_, reference) =
                            resolve_target(*slide, shape, shape_id, creation_id, &mut sel)?;
                        let reference = reference
                            .ok_or_else(|| DocError::InputRejected("无法解析选区形状 id".into()))?;
                        let mut extra = serde_json::Map::new();
                        extra.insert("durable".into(), serde_json::json!(reference));
                        extra.insert("dir".into(), serde_json::json!(dir));
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine(
                                "reorderElement",
                                *slide,
                                serde_json::Value::Object(extra),
                            ),
                        )
                    }
                    DocOpKind::AddElement {
                        slide,
                        offset,
                        element,
                        paragraphs,
                        fill,
                        src,
                    } => {
                        sel.slide.get_or_insert(*slide);
                        let mut extra = serde_json::Map::new();
                        extra.insert("kind".into(), serde_json::json!(element));
                        extra.insert("offset".into(), serde_json::json!({"x": offset[0], "y": offset[1], "cx": offset[2], "cy": offset[3]}));
                        if let Some(p) = paragraphs {
                            extra.insert("paragraphs".into(), serde_json::Value::Array(p.clone()));
                        }
                        if let Some(f) = fill {
                            extra.insert("fill".into(), serde_json::json!(f));
                        }
                        if let Some(s) = src {
                            extra.insert("src".into(), serde_json::json!(s));
                        }
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine(
                                "addElement",
                                *slide,
                                serde_json::Value::Object(extra),
                            ),
                        )
                    }
                    DocOpKind::DuplicateSlide { slide } => {
                        sel.slide.get_or_insert(*slide);
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine("duplicateSlide", *slide, serde_json::json!({})),
                        )
                    }
                    DocOpKind::DeleteSlide { slide } => {
                        sel.slide.get_or_insert(*slide);
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine("deleteSlide", *slide, serde_json::json!({})),
                        )
                    }
                    DocOpKind::AddBlankSlide { slide } => {
                        sel.slide.get_or_insert(*slide);
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine("addBlankSlide", *slide, serde_json::json!({})),
                        )
                    }
                    DocOpKind::MoveSlide { slide, to } => {
                        sel.slide.get_or_insert(*slide);
                        (
                            op_kind_name(&op.kind).to_string(),
                            String::new(),
                            action_for_engine("moveSlide", *slide, serde_json::json!({"to": to})),
                        )
                    }
                    _ => {
                        return Err(DocError::Unsupported(format!(
                            "受限 Node 引擎不支持该动作: {}",
                            op_kind_name(&op.kind)
                        )));
                    }
                };
                // Normalized shape id also goes on the request selection for
                // callers that display the target.
                if sel.slide.is_none() {
                    sel.slide = Some(match &op.kind {
                        DocOpKind::SetShapeText { slide, .. }
                        | DocOpKind::SetShapeRuns { slide, .. }
                        | DocOpKind::SetTransform { slide, .. }
                        | DocOpKind::SetFont { slide, .. }
                        | DocOpKind::ReorderElement { slide, .. }
                        | DocOpKind::AddElement { slide, .. }
                        | DocOpKind::DuplicateSlide { slide }
                        | DocOpKind::DeleteSlide { slide }
                        | DocOpKind::AddBlankSlide { slide }
                        | DocOpKind::MoveSlide { slide, .. } => *slide,
                        _ => 0,
                    });
                }
                let engine = self.engine.as_ref().ok_or_else(|| {
                    DocError::Unsupported("运行时缺失：未配置受限 Node 引擎".into())
                })?;
                let status = engine.status();
                if !status.available {
                    return Err(DocError::Unsupported(format!(
                        "运行时缺失：{}",
                        status
                            .reason
                            .unwrap_or_else(|| "受限 Node 引擎不可用".into())
                    )));
                }
                let selection_digest = request
                    .expected_digest
                    .clone()
                    .unwrap_or_else(|| base_revision.clone());
                // `action` is the only payload sent to slides.cjs; keys are
                // re-validated by the engine (unknown fields rejected).
                let outcome = engine
                    .apply(NodeEngineRequest {
                        bytes: candidate_bytes,
                        op: op_name,
                        selection: sel,
                        text,
                        selection_digest,
                        action: action.clone(),
                    })
                    .await?;
                // Engine output is only a candidate; Rust validation follows.
                outcome.bytes
            } else {
                super::apply_kind(format, &path, candidate_bytes, &op.kind)?
            };
            revision_chain = hex_digest(&candidate_bytes);
        }
        // Independent Rust validation + diff + affected objects.
        let mut diff = validate_candidate(format, &path, &base_bytes, &candidate_bytes, &ops)?;
        let affected = affected_objects(format, &path, &base_bytes, &candidate_bytes, &ops)?;
        diff.affected = affected.clone();
        let candidate_digest = hex_digest(&candidate_bytes);
        let candidate = PendingCandidate {
            op_id: ops[0].op_id.clone(),
            base_revision: base_revision.clone(),
            candidate_revision: candidate_digest.clone(),
            candidate_digest: candidate_digest.clone(),
            expires_at: now + CANDIDATE_TTL_MS,
            created_at: now,
            source,
            actor: ops[0].actor.clone(),
            backend,
            ops: ops.clone(),
            selection: request.selection.clone(),
            allowed_ops: request.allowed_ops.clone().unwrap_or_else(|| {
                capabilities_with(
                    format,
                    backend,
                    Some(&self.switches),
                    backend == WriteBackend::Node,
                )
                .allowed_ops
            }),
            affected,
            diff,
            scope: request.selection.as_ref().map(|_| ScopeCheck {
                ok: true,
                reason: None,
            }),
            bytes_len: candidate_bytes.len(),
            formulas: engine_meta
                .as_ref()
                .and_then(|meta| meta.get("formulas"))
                .cloned(),
            cells: xlsx_cells_meta(&base_bytes, &candidate_bytes, &ops),
            engine: engine_meta.as_ref().map(|meta| {
                let mut out = serde_json::Map::new();
                for key in [
                    "touchedEntries",
                    "removedEntries",
                    "addedEntries",
                    "allowed",
                    "allowedRemoved",
                    "allowedAdded",
                    "unexpected",
                    "changed",
                    "gateway",
                ] {
                    if let Some(value) = meta.get(key) {
                        out.insert(key.into(), value.clone());
                    }
                }
                serde_json::Value::Object(out)
            }),
        };
        // --- re-lock and store candidate metadata + bytes by digest ---
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        let lease = self.check_owner(&session, client_id.as_deref(), now)?;
        if session.view_revision != base_revision {
            return Err(DocError::RevisionMismatch {
                doc_id: session.doc_id.clone(),
                expected: session.view_revision.clone(),
                actual: base_revision,
            });
        }
        self.commit_owner(&mut session, lease, client_id.is_some());
        session
            .pending
            .retain(|item| item.op_id != candidate.op_id && now < item.expires_at);
        while session.pending.len() >= MAX_CANDIDATES_PER_DOC {
            let removed = session.pending.remove(0);
            session.candidates_bytes.remove(&removed.candidate_digest);
        }
        session
            .snapshots
            .insert(candidate_digest.clone(), candidate_bytes.clone());
        session
            .candidates_bytes
            .insert(candidate_digest.clone(), candidate_bytes);
        session.pending.push(candidate.clone());
        session.prune_versions();
        self.sync_draft(&session);
        Ok(PreparedResult {
            candidate: candidate.summary(now, false),
            snapshot: session.snapshot(client_id.as_deref(), now),
            replayed: false,
        })
    }

    /// Commit a prepared candidate. Re-locks, re-checks revision/lease and
    /// idempotency. A stale or expired candidate is dropped and rejected.
    pub fn commit_candidate(
        &self,
        doc_id: &str,
        op_id: &str,
        client_id: Option<&str>,
    ) -> Result<CommitResult, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        if let Some(reason) = session.effective_switches().read_only_reason {
            // Still allow idempotent replay of an already committed op.
            let replay = session.committed_results.get(op_id).cloned().or_else(|| {
                session.seen_ops.contains(op_id).then(|| CandidateSummary {
                    op_id: op_id.to_string(),
                    base_revision: String::new(),
                    candidate_revision: session.view_revision.clone(),
                    candidate_digest: session.view_revision.clone(),
                    expires_at: 0,
                    created_at: now,
                    source: "commit".into(),
                    actor: Actor::default(),
                    backend: session.backend,
                    ops: Vec::new(),
                    selection: None,
                    allowed_ops: Vec::new(),
                    affected: Vec::new(),
                    diff: CandidateDiff::default(),
                    scope: None,
                    expired: false,
                    replay: true,
                    formulas: None,
                    engine: None,
                    cells: None,
                })
            });
            if let Some(mut result) = replay {
                result.replay = true;
                return Ok(CommitResult {
                    snapshot: session.snapshot(client_id, now),
                    result,
                    replayed: true,
                });
            }
            return Err(DocError::ReadOnly(reason.message));
        }
        if let Some(existing) = session.committed_results.get(op_id) {
            let mut result = existing.clone();
            result.replay = true;
            return Ok(CommitResult {
                snapshot: session.snapshot(client_id, now),
                result,
                replayed: true,
            });
        }
        let Some(index) = session.pending.iter().position(|item| item.op_id == op_id) else {
            if session.seen_ops.contains(op_id) {
                let snapshot = session.snapshot(client_id, now);
                return Ok(CommitResult {
                    snapshot: snapshot.clone(),
                    result: CandidateSummary {
                        op_id: op_id.to_string(),
                        base_revision: String::new(),
                        candidate_revision: snapshot.view_revision.clone(),
                        candidate_digest: snapshot.view_revision,
                        expires_at: 0,
                        created_at: now,
                        source: "commit".into(),
                        actor: Actor::default(),
                        backend: session.backend,
                        ops: Vec::new(),
                        selection: None,
                        allowed_ops: Vec::new(),
                        affected: Vec::new(),
                        diff: CandidateDiff::default(),
                        scope: None,
                        expired: false,
                        replay: true,
                        formulas: None,
                        engine: None,
                        cells: None,
                    },
                    replayed: true,
                });
            }
            return Err(DocError::NotFound(format!("候选不存在: {op_id}")));
        };
        let candidate = session.pending[index].clone();
        if now >= candidate.expires_at {
            session.pending.remove(index);
            session.candidates_bytes.remove(&candidate.candidate_digest);
            self.sync_draft(&session);
            return Err(DocError::CandidateExpired(format!("候选已过期: {op_id}")));
        }
        if candidate.base_revision != session.view_revision {
            session.pending.remove(index);
            session.candidates_bytes.remove(&candidate.candidate_digest);
            self.sync_draft(&session);
            return Err(DocError::RevisionMismatch {
                doc_id: session.doc_id.clone(),
                expected: session.view_revision.clone(),
                actual: candidate.base_revision.clone(),
            });
        }
        let lease = self.check_owner(&session, client_id, now)?;
        let Some(bytes) = session
            .candidates_bytes
            .get(&candidate.candidate_digest)
            .cloned()
        else {
            return Err(DocError::Internal("候选内容缺失，请重新准备".into()));
        };
        if hex_digest(&bytes) != candidate.candidate_revision {
            session.pending.remove(index);
            session.candidates_bytes.remove(&candidate.candidate_digest);
            return Err(DocError::InputRejected("候选摘要不匹配，已拒绝".into()));
        }
        let diff = validate_candidate(
            session.format,
            &session.path,
            &session.view,
            &bytes,
            &candidate.ops,
        )?;
        // --- commit point: no fallible work below ---
        self.commit_owner(&mut session, lease, client_id.is_some());
        session.pending.remove(index);
        session.candidates_bytes.remove(&candidate.candidate_digest);
        let prior_digest = hex_digest(&session.view);
        let prior_view = session.view.clone();
        session.snapshots.insert(prior_digest, prior_view);
        session
            .snapshots
            .insert(candidate.candidate_digest.clone(), bytes.clone());
        session.version_counter += 1;
        let version = format!("v{}", session.version_counter);
        let record = VersionRecord {
            version: version.clone(),
            parent: Some(session.view_revision.clone()),
            op_id: Some(op_id.to_string()),
            timestamp: now,
            source: candidate.source.clone(),
            actor: Some(candidate.actor.clone()),
            summary: super::oplog::summarize(&candidate.ops[0].kind),
            undone: false,
            redo_of: None,
            digest: candidate.candidate_digest.clone(),
        };
        session.versions.push(record);
        session.current_version = Some(version);
        session.redo_stack.clear();
        for op in &candidate.ops {
            session.seen_ops.insert(op.op_id.clone());
            session.staged_ops.push(op.clone());
        }
        session.view = bytes;
        session.view_revision = candidate.candidate_revision.clone();
        session.dirty = true;
        session.save_state = if session.conflict.is_some() {
            SaveState::Conflict
        } else {
            SaveState::Dirty
        };
        let mut summary = candidate.summary(now, false);
        let mut diff = diff;
        diff.affected = candidate.affected.clone();
        summary.diff = diff;
        summary.affected = candidate.affected.clone();
        summary.replay = false;
        session
            .committed_results
            .insert(op_id.to_string(), summary.clone());
        session.prune_versions();
        self.persist_ops(&session.doc_id, &session.path, &candidate.ops);
        self.sync_draft(&session);
        Ok(CommitResult {
            snapshot: session.snapshot(client_id, now),
            result: summary,
            replayed: false,
        })
    }

    pub fn reject_candidate(&self, doc_id: &str, op_id: &str) -> Result<InspectResult, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        if let Some(index) = session.pending.iter().position(|item| item.op_id == op_id) {
            let removed = session.pending.remove(index);
            session.candidates_bytes.remove(&removed.candidate_digest);
        }
        self.sync_draft(&session);
        Ok(self.inspect_session(&session, now_ms()))
    }

    /// Undo the last AI application by producing a new version. Refuses when
    /// later manual edits exist so hand edits are never discarded.
    pub fn undo_last_ai(
        &self,
        doc_id: &str,
        client_id: Option<&str>,
    ) -> Result<CommitResult, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        let lease = self.check_owner(&session, client_id, now)?;
        let latest_is_ai = session.versions.last().is_some_and(|record| {
            !record.undone
                && record.redo_of.is_none()
                && record
                    .actor
                    .as_ref()
                    .is_some_and(|actor| matches!(actor, Actor::Agent { .. }))
        });
        if !latest_is_ai {
            return Err(DocError::InputRejected(
                "当前版本不是可撤销的 AI 修改（后续手改不会被覆盖）".into(),
            ));
        }
        let Some(record) = session.versions.last().cloned() else {
            return Err(DocError::NotFound("没有可撤销的 AI 操作".into()));
        };
        let parent = record
            .parent
            .clone()
            .ok_or_else(|| DocError::Internal("撤销目标缺少父版本".into()))?;
        let bytes = session
            .snapshots
            .get(&parent)
            .cloned()
            .or_else(|| (parent == session.disk_revision).then(|| session.base.clone()))
            .ok_or_else(|| DocError::Internal("撤销所需的快照缺失".into()))?;
        super::validate_bytes(session.format, &session.path, &bytes)?;
        let revision = hex_digest(&bytes);
        if let Some(last) = session.versions.last_mut() {
            last.undone = true;
        }
        session.version_counter += 1;
        let version = format!("v{}", session.version_counter);
        let undo_id = format!("undo:{}", record.op_id.clone().unwrap_or_default());
        session.snapshots.insert(revision.clone(), bytes.clone());
        let prior_revision = session.view_revision.clone();
        session.versions.push(VersionRecord {
            version: version.clone(),
            parent: Some(prior_revision),
            op_id: Some(undo_id.clone()),
            timestamp: now,
            source: "undo".into(),
            actor: Some(Actor::Agent {
                task: None,
                turn: None,
            }),
            summary: format!("撤销 {}", record.summary),
            undone: false,
            redo_of: Some(record.version.clone()),
            digest: revision.clone(),
        });
        session.current_version = Some(version);
        session.redo_stack.push(record.version.clone());
        session.seen_ops.insert(undo_id.clone());
        self.commit_owner(&mut session, lease, client_id.is_some());
        session.view = bytes;
        session.view_revision = revision.clone();
        session.dirty = true;
        session.save_state = if session.conflict.is_some() {
            SaveState::Conflict
        } else {
            SaveState::Dirty
        };
        let summary = CandidateSummary {
            op_id: undo_id.clone(),
            base_revision: record.parent.clone().unwrap_or_default(),
            candidate_revision: revision.clone(),
            candidate_digest: revision,
            expires_at: 0,
            created_at: now,
            source: "undo".into(),
            actor: Actor::Agent {
                task: None,
                turn: None,
            },
            backend: session.backend,
            ops: Vec::new(),
            selection: None,
            allowed_ops: Vec::new(),
            affected: Vec::new(),
            diff: CandidateDiff::default(),
            scope: None,
            expired: false,
            replay: false,
            formulas: None,
            engine: None,
            cells: None,
        };
        session.committed_results.insert(undo_id, summary.clone());
        self.sync_draft(&session);
        Ok(CommitResult {
            snapshot: session.snapshot(client_id, now),
            result: summary,
            replayed: false,
        })
    }

    /// Revert the most recent transaction (any actor) as a new version.
    /// Used for manual region batches (paste/fill/clear/style), each of which
    /// is exactly one version. Refuses when there is no undone-able version
    /// or the latest record was already undone.
    pub fn undo_last_change(
        &self,
        doc_id: &str,
        client_id: Option<&str>,
    ) -> Result<CommitResult, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        let lease = self.check_owner(&session, client_id, now)?;
        let record = session
            .versions
            .last()
            .filter(|record| !record.undone && record.redo_of.is_none())
            .cloned()
            .ok_or_else(|| DocError::InputRejected("没有可撤销的操作".into()))?;
        let parent = record
            .parent
            .clone()
            .ok_or_else(|| DocError::Internal("撤销目标缺少父版本".into()))?;
        let bytes = session
            .snapshots
            .get(&parent)
            .cloned()
            .or_else(|| (parent == session.disk_revision).then(|| session.base.clone()))
            .ok_or_else(|| DocError::Internal("撤销所需的快照缺失".into()))?;
        super::validate_bytes(session.format, &session.path, &bytes)?;
        let revision = hex_digest(&bytes);
        if let Some(last) = session.versions.last_mut() {
            last.undone = true;
        }
        session.version_counter += 1;
        let version = format!("v{}", session.version_counter);
        let undo_id = format!("undo:{}", record.op_id.clone().unwrap_or_default());
        session.snapshots.insert(revision.clone(), bytes.clone());
        let prior_revision = session.view_revision.clone();
        session.versions.push(VersionRecord {
            version: version.clone(),
            parent: Some(prior_revision),
            op_id: Some(undo_id.clone()),
            timestamp: now,
            source: "undo".into(),
            actor: record.actor.clone(),
            summary: format!("撤销 {}", record.summary),
            undone: false,
            redo_of: Some(record.version.clone()),
            digest: revision.clone(),
        });
        session.current_version = Some(version);
        session.redo_stack.push(record.version.clone());
        session.seen_ops.insert(undo_id.clone());
        self.commit_owner(&mut session, lease, client_id.is_some());
        session.view = bytes;
        session.view_revision = revision.clone();
        session.dirty = true;
        session.save_state = if session.conflict.is_some() {
            SaveState::Conflict
        } else {
            SaveState::Dirty
        };
        let undo_actor = session.versions.last().and_then(|r| r.actor.clone());
        let summary = CandidateSummary {
            op_id: undo_id.clone(),
            base_revision: record.parent.clone().unwrap_or_default(),
            candidate_revision: revision.clone(),
            candidate_digest: revision,
            expires_at: 0,
            created_at: now,
            source: "undo".into(),
            actor: undo_actor.unwrap_or_default(),
            backend: session.backend,
            ops: Vec::new(),
            selection: None,
            allowed_ops: Vec::new(),
            affected: Vec::new(),
            diff: CandidateDiff::default(),
            scope: None,
            expired: false,
            replay: false,
            formulas: None,
            engine: None,
            cells: None,
        };
        session.committed_results.insert(undo_id, summary.clone());
        self.sync_draft(&session);
        Ok(CommitResult {
            snapshot: session.snapshot(client_id, now),
            result: summary,
            replayed: false,
        })
    }

    pub fn inspect_doc(
        &self,
        doc_id: Option<&str>,
        path: Option<&str>,
        client_id: Option<&str>,
    ) -> Result<InspectResult, DocError> {
        let _ = client_id;
        if let Some(doc_id) = doc_id {
            let handle = self.handle(doc_id)?;
            let mut session = Self::lock_session(&handle)?;
            let now = now_ms();
            self.refresh_owner(&mut session, now);
            return Ok(self.inspect_session(&session, now));
        }
        let path = normalize_path(path.unwrap_or(""))?;
        let node_ok = self.node_available();
        if let Some(reason) = super::capabilities::format_read_only_reason(&path) {
            let format = DocumentFormat::Text;
            let switches = super::capabilities::EffectiveSwitches::from_switches_with_runtime(
                format,
                false,
                &self.switches,
                node_ok,
            );
            return Ok(InspectResult {
                doc_id: DocumentId::derive(&self.workspace_id, &path)?
                    .as_str()
                    .to_owned(),
                path,
                format,
                backend: WriteBackend::Rust,
                view_revision: String::new(),
                disk_revision: String::new(),
                capabilities: capabilities(format, WriteBackend::Rust),
                read_only: true,
                read_only_reason: Some(reason),
                engine: engine_status(self.engine.as_deref()),
                pending: Vec::new(),
                history: Vec::new(),
                can_undo: false,
                can_redo: false,
                switches: Some(switches),
            });
        }
        let doc_id = DocumentId::derive(&self.workspace_id, &path)?;
        let format = DocumentFormat::from_path(&path)?;
        // P5 read switch: when read is disabled the content must not be
        // served; inspect still answers with an explicit read-only reason.
        let read_reason = self.switches.read_block_reason(format);
        let bytes = match read_reason {
            Some(_) => Vec::new(),
            None => self
                .files
                .read(&path, MAX_BYTES)
                .map_err(|e| map_read_error(&e, &path))?,
        };
        let revision = super::files::digest(&bytes);
        let default_backend = self.switches.default_backend(format, node_ok).0;
        let effective = super::capabilities::EffectiveSwitches::from_switches_with_runtime(
            format,
            false,
            &self.switches,
            node_ok,
        );
        let mut reason = read_reason;
        if !format.is_office()
            && reason.is_none()
            && !bytes.is_empty()
            && std::str::from_utf8(&bytes).is_err()
        {
            reason = Some(ReadOnlyReason::new("not_utf8", "非 UTF-8 文本，只读"));
        }
        let read_only_reason = reason.or_else(|| effective.read_only_reason.clone());
        Ok(InspectResult {
            doc_id: doc_id.as_str().to_owned(),
            path,
            format,
            backend: default_backend,
            view_revision: revision.clone(),
            disk_revision: revision,
            capabilities: super::capabilities::capabilities_with(
                format,
                default_backend,
                Some(&self.switches),
                false,
            ),
            read_only: read_only_reason.is_some(),
            read_only_reason,
            engine: engine_status(self.engine.as_deref()),
            pending: Vec::new(),
            history: Vec::new(),
            can_undo: false,
            can_redo: false,
            switches: Some(effective),
        })
    }

    fn inspect_session(&self, session: &DocumentSession, now: u64) -> InspectResult {
        let latest_is_ai = session.versions.last().is_some_and(|record| {
            !record.undone
                && record.redo_of.is_none()
                && record
                    .actor
                    .as_ref()
                    .is_some_and(|actor| matches!(actor, Actor::Agent { .. }))
        });
        let trial = session.backend == WriteBackend::Node;
        let effective = session.effective_switches_with_runtime(self.node_available());
        let read_reason = self.switches.read_block_reason(session.format);
        let switch_reason = read_reason
            .clone()
            .or_else(|| effective.read_only_reason.clone())
            .or_else(|| session.read_only_reason());
        let capabilities = super::capabilities::capabilities_with(
            session.format,
            session.backend,
            Some(&self.switches),
            trial,
        );
        InspectResult {
            doc_id: session.doc_id.clone(),
            path: session.path.clone(),
            format: session.format,
            backend: session.backend,
            view_revision: session.view_revision.clone(),
            disk_revision: session.disk_revision.clone(),
            capabilities,
            read_only: switch_reason.is_some(),
            read_only_reason: switch_reason,
            engine: engine_status(self.engine.as_deref()),
            pending: session
                .pending
                .iter()
                .filter(|item| item.expires_at > now)
                .map(|item| item.summary(now, false))
                .collect(),
            history: session
                .versions
                .iter()
                .map(|record| HistoryEntry {
                    version: record.version.clone(),
                    parent: record.parent.clone(),
                    op_id: record.op_id.clone(),
                    actor: record.actor.clone(),
                    source: record.source.clone(),
                    summary: record.summary.clone(),
                    undone: record.undone,
                })
                .collect(),
            can_undo: latest_is_ai,
            can_redo: !session.redo_stack.is_empty(),
            switches: Some(effective),
        }
    }

    pub(crate) fn txn_state(&self, session: &DocumentSession) -> TxnState {
        TxnState {
            backend: Some(session.backend),
            pending: session.pending.clone(),
            versions: session.versions.clone(),
            redo_stack: session.redo_stack.clone(),
            version_counter: session.version_counter,
            current_version: session.current_version.clone(),
        }
    }
    /// Lock the session's single write backend (Rust default or restricted
    /// Node engine). Only allowed before the session has any edits.
    pub fn set_backend(
        &self,
        doc_id: &str,
        backend: WriteBackend,
        client_id: Option<&str>,
    ) -> Result<DocumentSnapshot, DocError> {
        let handle = self.handle(doc_id)?;
        let mut session = Self::lock_session(&handle)?;
        let now = now_ms();
        if backend == session.backend {
            return Ok(session.snapshot(client_id, now));
        }
        if session.dirty
            || !session.staged_ops.is_empty()
            || !session.pending.is_empty()
            || !session.versions.is_empty()
        {
            return Err(DocError::ReadOnly("会话已有修改，写入后端不能切换".into()));
        }
        // P5 rollout switch: a backend not enabled by switches is refused with
        // the admin-readable reason. Explicit `set_backend` to Node is the
        // per-session opt-in for a writeback in internal trial; when writeback
        // is disabled it stays refused.
        if let Err(reason) = self.switches.backend_transition(
            session.format,
            session.backend,
            backend,
            backend == WriteBackend::Node,
        ) {
            return Err(DocError::Unsupported(reason));
        }
        let caps = capabilities_with(
            session.format,
            backend,
            Some(&self.switches),
            backend == WriteBackend::Node,
        );
        if caps.allowed_ops.is_empty() {
            let reason = caps
                .unsupported_ops
                .first()
                .map(|item| item.reason.clone())
                .unwrap_or_else(|| "该文档格式不支持此写入后端".into());
            return Err(DocError::Unsupported(format!(
                "后端 {} 不支持 {}: {reason}",
                backend.as_str(),
                session.path
            )));
        }
        let lease = self.check_owner(&session, client_id, now)?;
        self.commit_owner(&mut session, lease, client_id.is_some());
        session.backend = backend;
        self.sync_draft(&session);
        Ok(session.snapshot(client_id, now))
    }
}

fn engine_status(engine: Option<&dyn NodeEngine>) -> EngineStatus {
    engine_status_pub(engine)
}

/// Public engine status helper shared with P5 status reporting.
pub(crate) fn engine_status_pub(engine: Option<&dyn NodeEngine>) -> EngineStatus {
    match engine {
        Some(engine) => engine.status(),
        None => EngineStatus {
            available: false,
            reason: Some("受限 Node 引擎未配置（运行时缺失）".into()),
        },
    }
}
