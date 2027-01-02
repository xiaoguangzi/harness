//! Agent-facing document session tools.
//!
//! These tools operate on the same `DocumentStore` as the web editor, so the
//! agent and the user share one session, revision and staged op log. Without
//! an injected store the tools are not registered and the other file tools
//! keep their original behaviour.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use harness_workspace::documents::{
    Actor, CellEdit, CellStyle, CellValue, DocError, DocOp, DocOpKind, DocumentSnapshot,
    DocumentStore, OfficeEdit, ResolveAction, Selection, SheetRef, TxnRequest, Underline,
    txn::op_kind_name,
};
use harness_workspace::scheduling;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, ToolOutput, parse_input};

/// Task/turn metadata injected around an agent turn by the host server.
#[derive(Clone, Debug, Default)]
pub struct ActorContext {
    pub task: Option<u64>,
    pub turn: Option<String>,
}

tokio::task_local! {
    static ACTOR: ActorContext;
}

/// Runs `future` with the given task/turn actor context.
pub async fn actor_scope<F: Future>(context: ActorContext, future: F) -> F::Output {
    ACTOR.scope(context, future).await
}

fn current_actor() -> Actor {
    match ACTOR.try_with(Clone::clone) {
        Ok(context) => Actor::Agent {
            task: context.task,
            turn: context.turn,
        },
        Err(_) => Actor::Agent {
            task: None,
            turn: None,
        },
    }
}

fn absolute_for(store: &DocumentStore, raw: &str) -> PathBuf {
    if let Some(relative) = store.relative(Path::new(raw)) {
        store.absolute(&relative)
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        store.absolute(raw)
    }
}

fn file_access_for(_store: &DocumentStore, path: &Path) -> scheduling::Access {
    scheduling::file_access(&json!({"path": path.to_string_lossy()}))
}

fn root_access(store: &DocumentStore) -> scheduling::Access {
    file_access_for(store, &store.absolute(""))
}

fn doc_access(store: &DocumentStore, doc_id: &str) -> scheduling::Access {
    match store.path_of(doc_id) {
        Ok(path) => file_access_for(store, &store.absolute(&path)),
        Err(_) => root_access(store),
    }
}

fn relative_path(store: &DocumentStore, raw: &str) -> Result<String, ToolOutput> {
    store
        .relative(Path::new(raw))
        .ok_or_else(|| ToolOutput::error(format!("path must be inside the workspace: {raw}")))
}

fn doc_error(error: DocError) -> ToolOutput {
    let text = serde_json::to_string_pretty(&error.body())
        .unwrap_or_else(|_| format!("{}: {}", error.code(), error.message()));
    ToolOutput::error(text)
}

fn spawn_error(error: tokio::task::JoinError) -> ToolOutput {
    ToolOutput::error(format!("document operation failed: {error}"))
}

async fn blocking_doc<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, DocError> + Send + 'static,
) -> Result<T, ToolOutput> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(spawn_error)?
        .map_err(doc_error)
}

/// Derive the XLSX selection scope (sheet + bounding A1 range) for a batch
/// that does not carry one. Refuses batches spanning more than one sheet.
fn derive_xlsx_selection(ops: &[DocOp]) -> Option<Selection> {
    let same = |a: &SheetRef, b: &SheetRef| match (a, b) {
        (SheetRef::Name(x), SheetRef::Name(y)) => x == y,
        (SheetRef::Index(x), SheetRef::Index(y)) => x == y,
        _ => false,
    };
    let mut sheet: Option<SheetRef> = None;
    let mut cells: Vec<String> = Vec::new();
    for op in ops {
        match &op.kind {
            DocOpKind::SetCell { sheet: s, cell, .. }
            | DocOpKind::SetFormula { sheet: s, cell, .. } => {
                match &sheet {
                    None => sheet = Some(s.clone()),
                    Some(existing) => {
                        if !same(existing, s) {
                            return None;
                        }
                    }
                }
                cells.push(cell.clone());
            }
            DocOpKind::ApplyCells { sheet: s, edits } => {
                match &sheet {
                    None => sheet = Some(s.clone()),
                    Some(existing) => {
                        if !same(existing, s) {
                            return None;
                        }
                    }
                }
                for edit in edits {
                    let target = edit.sheet.as_ref().unwrap_or(s);
                    if !same(sheet.as_ref()?, target) {
                        return None;
                    }
                    cells.push(edit.cell.clone());
                }
            }
            _ => return None,
        }
    }
    if cells.is_empty() {
        return None;
    }
    let mut min_row = u32::MAX;
    let mut min_col = u32::MAX;
    let mut max_row = 0u32;
    let mut max_col = 0u32;
    for cell in cells {
        let pos = harness_workspace::documents::xlsx_validate::parse_a1(&cell).ok()?;
        min_row = min_row.min(pos.row);
        min_col = min_col.min(pos.col);
        max_row = max_row.max(pos.row);
        max_col = max_col.max(pos.col);
    }
    let a1 = harness_workspace::documents::xlsx_validate::a1_of;
    let range = if min_row == max_row && min_col == max_col {
        a1(harness_workspace::documents::xlsx_validate::CellPos {
            row: min_row,
            col: min_col,
        })
    } else {
        format!(
            "{}:{}",
            a1(harness_workspace::documents::xlsx_validate::CellPos {
                row: min_row,
                col: min_col
            }),
            a1(harness_workspace::documents::xlsx_validate::CellPos {
                row: max_row,
                col: max_col
            })
        )
    };
    Some(Selection {
        unit: Some("range".into()),
        sheet,
        range: Some(range),
        ..Selection::default()
    })
}

fn summary(snapshot: &DocumentSnapshot) -> Value {
    json!({
        "doc_id": snapshot.doc_id,
        "path": snapshot.path,
        "format": snapshot.format,
        "disk_revision": snapshot.disk_revision,
        "view_revision": snapshot.view_revision,
        "dirty": snapshot.dirty,
        "save_state": snapshot.save_state,
        "owner": snapshot.owner,
        "read_only": snapshot.read_only,
        "read_only_reason": snapshot.read_only_reason,
        "backend": snapshot.backend,
        "conflict": snapshot.conflict,
        "size": snapshot.size,
        "staged_ops": snapshot.staged_ops.len(),
        "op_ids": snapshot.staged_ops.iter().map(|op| op.op_id.clone()).collect::<Vec<_>>(),
    })
}

fn truncate_chars(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (count, ch) in text.chars().enumerate() {
        if count >= max {
            out.push_str("…");
            break;
        }
        out.push(ch);
    }
    out
}

fn open_result(snapshot: &DocumentSnapshot) -> Value {
    let mut value = summary(snapshot);
    if let Some(text) = &snapshot.text {
        value["text_preview"] = json!(truncate_chars(text, 2000));
        value["text_chars"] = json!(text.chars().count());
    }
    if let Some(blocks) = &snapshot.blocks {
        let preview: Vec<Value> = blocks
            .iter()
            .take(20)
            .map(|block| {
                let mut value = json!({
                    "id": block.id,
                    "label": block.label,
                    "text": truncate_chars(&block.text, 500),
                    "editable": block.editable,
                    "table": block.table,
                });
                for (key, field) in [
                    ("block_id", block.block_id.as_ref().map(|v| json!(v))),
                    ("style", block.style.as_ref().map(|v| json!(v))),
                    ("sheet", block.sheet.as_ref().map(|v| json!(v))),
                    ("sheet_index", block.sheet_index.map(|v| json!(v))),
                    ("cell", block.cell.as_ref().map(|v| json!(v))),
                    ("formula", block.formula.as_ref().map(|v| json!(v))),
                    ("slide", block.slide.map(|v| json!(v))),
                    ("shape", block.shape.as_ref().map(|v| json!(v))),
                    ("shape_id", block.shape_id.map(|v| json!(v))),
                    ("bounds_emu", block.bounds_emu.map(|v| json!(v))),
                    ("table_ref", block.table_ref.as_ref().map(|v| json!(v))),
                ] {
                    if let Some(field) = field {
                        value[key] = field;
                    }
                }
                value
            })
            .collect();
        value["block_count"] = json!(blocks.len());
        value["blocks_preview"] = json!(preview);
        value["blocks_truncated"] = json!(blocks.len() > 20);
    }
    value
}

fn read_result(snapshot: &DocumentSnapshot, offset: Option<usize>, limit: Option<usize>) -> Value {
    let mut value = summary(snapshot);
    value["staged_ops_detail"] = json!(snapshot.staged_ops);
    if let Some(text) = &snapshot.text {
        let total = text.lines().count();
        value["total_lines"] = json!(total);
        if offset.is_none() && limit.is_none() {
            value["text"] = json!(text);
        } else {
            let start = offset.unwrap_or(1).max(1);
            let count = limit.unwrap_or(200).max(1);
            let selected: Vec<&str> = text.lines().skip(start - 1).take(count).collect();
            value["text"] = json!(selected.join("\n"));
            value["offset"] = json!(start);
            value["limit"] = json!(count);
            value["has_more"] = json!(start - 1 + selected.len() < total);
        }
    }
    if let Some(blocks) = &snapshot.blocks {
        let total = blocks.len();
        let start = offset.unwrap_or(0);
        let count = limit.unwrap_or(200).max(1);
        let selected: Vec<_> = blocks.iter().skip(start).take(count).cloned().collect();
        value["blocks"] = json!(selected);
        value["total_blocks"] = json!(total);
        value["offset"] = json!(start);
        value["limit"] = json!(count);
        value["has_more"] = json!(start + selected.len() < total);
    }
    value
}

fn tool_json(value: Value) -> ToolOutput {
    ToolOutput::ok(serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()))
        .with_value(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenInput {
    path: String,
}

pub struct DocOpenTool {
    documents: Arc<DocumentStore>,
}

impl DocOpenTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocOpenTool {
    fn name(&self) -> &str {
        "doc_open"
    }

    fn description(&self) -> &str {
        "Open a workspace file in a shared document session (or join the existing session). \
         Returns doc_id, format, disk_revision and view_revision plus a content/block summary. \
         Formats: text files, docx, xlsx, pptx (editable); docm/xlsm/pptm/odt are read-only previews \
         and cannot be opened for editing. While a path is open, write/edit/office run/pack are \
         refused for it: use doc_read, doc_apply, doc_save, doc_save_as and doc_reload instead."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["path"],
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Workspace-relative path of the file to open."
                }
            }
        })
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        file_access_for(
            &self.documents,
            &absolute_for(&self.documents, input["path"].as_str().unwrap_or("")),
        )
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: OpenInput = parse_input!(input);
        let path = match relative_path(&self.documents, &input.path) {
            Ok(path) => path,
            Err(error) => return error,
        };
        let store = self.documents.clone();
        match blocking_doc(move || store.open(&path, None)).await {
            Ok(snapshot) => tool_json(open_result(&snapshot)),
            Err(error) => error,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyInput {}

pub struct DocListTool {
    documents: Arc<DocumentStore>,
}

impl DocListTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocListTool {
    fn name(&self) -> &str {
        "doc_list"
    }

    fn description(&self) -> &str {
        "List the document sessions currently open in the workspace, with doc_id, path, format, \
         disk_revision, view_revision, dirty, save_state, owner lease and staged op count."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {}
        })
    }

    fn read_only(&self) -> bool {
        true
    }

    fn access(&self, _input: &Value) -> scheduling::Access {
        root_access(&self.documents)
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let _: EmptyInput = parse_input!(input);
        let store = self.documents.clone();
        match tokio::task::spawn_blocking(move || store.list(None))
            .await
            .map_err(spawn_error)
        {
            Ok(snapshots) => {
                let documents: Vec<Value> = snapshots.iter().map(summary).collect();
                tool_json(json!({"documents": documents}))
            }
            Err(error) => error,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    doc_id: String,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

pub struct DocReadTool {
    documents: Arc<DocumentStore>,
}

impl DocReadTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocReadTool {
    fn name(&self) -> &str {
        "doc_read"
    }

    fn description(&self) -> &str {
        "Read a document session's current view (text or Office blocks) and revisions without \
         reading the raw disk file. For text files offset is a 1-based line number and limit is \
         the number of lines (default all); for Office files offset is a 0-based block index and \
         limit is the number of blocks (default 200). Staged ops include actor and timestamp."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["doc_id"],
            "properties": {
                "doc_id": { "type": "string", "description": "Document id returned by doc_open/doc_list." },
                "offset": { "type": "integer", "description": "Text: 1-based starting line; Office: 0-based starting block." },
                "limit": { "type": "integer", "description": "Maximum lines (text) or blocks (Office) to return." }
            }
        })
    }

    fn read_only(&self) -> bool {
        true
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        doc_access(&self.documents, input["doc_id"].as_str().unwrap_or(""))
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: ReadInput = parse_input!(input);
        let doc_id = input.doc_id;
        let store = self.documents.clone();
        match blocking_doc(move || store.snapshot(&doc_id, None)).await {
            Ok(snapshot) => tool_json(read_result(&snapshot, input.offset, input.limit)),
            Err(error) => error,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyOpInput {
    #[serde(default)]
    op_id: Option<String>,
    #[serde(default)]
    base_revision: Option<String>,
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    edits: Option<Vec<OfficeEdit>>,
    #[serde(default)]
    sheet: Option<SheetRef>,
    #[serde(default)]
    cell: Option<String>,
    #[serde(default)]
    value: Option<CellValue>,
    #[serde(default)]
    formula: Option<String>,
    #[serde(default)]
    after_block_id: Option<String>,
    #[serde(default)]
    before_block_id: Option<String>,
    #[serde(default)]
    style: Option<String>,
    #[serde(default)]
    block_id: Option<String>,
    #[serde(default)]
    bold: Option<bool>,
    #[serde(default)]
    italic: Option<bool>,
    #[serde(default)]
    underline: Option<Underline>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    table: Option<usize>,
    #[serde(default)]
    row: Option<usize>,
    #[serde(default)]
    col: Option<usize>,
    #[serde(default)]
    slide: Option<u32>,
    #[serde(default)]
    shape: Option<String>,
    #[serde(default)]
    shape_id: Option<u32>,
    x: Option<i64>,
    y: Option<i64>,
    cx: Option<i64>,
    cy: Option<i64>,
    /// XLSX apply_cells: batch of cell edits (A1 addresses).
    #[serde(default)]
    cells: Option<Vec<AgentCellEdit>>,
}

/// Agent-facing cell edit (A1 address, optional style). Converted to the
/// shared `CellEdit` type before the transaction layer validates it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentCellEdit {
    cell: String,
    #[serde(default)]
    value: Option<CellValue>,
    #[serde(default)]
    formula: Option<String>,
    #[serde(default)]
    blank: Option<bool>,
    #[serde(default)]
    style: Option<CellStyle>,
    #[serde(default)]
    style_reset: Option<bool>,
    #[serde(default)]
    sheet: Option<SheetRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyInput {
    doc_id: String,
    base_revision: String,
    ops: Vec<ApplyOpInput>,
    #[serde(default)]
    selection: Option<Selection>,
    #[serde(default)]
    expected_digest: Option<String>,
    #[serde(default)]
    allowed_ops: Option<Vec<String>>,
}

pub struct DocApplyTool {
    documents: Arc<DocumentStore>,
}

impl DocApplyTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocApplyTool {
    fn name(&self) -> &str {
        "doc_apply"
    }

    fn description(&self) -> &str {
        "Stage one or more semantic ops in a document session without writing disk yet. \
         Required base_revision must equal the current view_revision from doc_open/doc_read/doc_apply. \
         Ops are applied in order; each op may carry an op_id (reusing an op_id is idempotent) and \
         actor/timestamp are recorded automatically. All ops in a batch are atomic (any failure leaves \
         the session unchanged). Supported kinds (kind matches doc_open block metadata): \
         Text: replace_text {text}. \
         Office legacy: replace_office_blocks {edits:[{id,text}]} (formula cells stay read-only). \
         XLSX: set_cell {sheet, cell, value} (value string/number/bool; sheet = sheet name or 1-based \
         worksheet number; cell like A1; writes inlineStr so sharedStrings is untouched); \
         set_formula {sheet, cell, formula} (leading = optional; clears stale cached value and sets \
         workbook calcPr fullCalcOnLoad=1; protected sheets and shared/array formulas are rejected). \
         apply_cells {sheet, cells:[{cell, value?|formula?|blank?, style?, styleReset?}]} is a single \
         region transaction through the restricted Node xlsx-gateway engine: full-range precheck \
         (protected sheets/ranges, merged cells, shared/array formulas, unloaded areas reject the \
         whole batch), style-only edits use writeValue=false, interactive formula results are \
         cached for dependent formulas, and Rust independently validates the candidate. A Node \
         session also accepts set_cell/set_formula mapped to the same engine. \
         DOCX: block_id is the stable block_id from doc_open/doc_read (w14:paraId or content hash; \
         numeric block id also accepted). insert_paragraph {after_block_id|before_block_id, text, style?} \
         (style e.g. Heading1/Normal); delete_paragraph {block_id} (sectPr/last paragraph protected); \
         set_paragraph_style {block_id, style}; set_run_format {block_id, bold?, italic?, \
         underline?, color?} (color RRGGBB or auto; underline bool or single/double/none); \
         set_table_cell {table, row, col, text} (0-based indexes). \
         PPTX: set_shape_bounds {slide, shape_id, x, y, cx, cy} in EMU (9525 per px; see block.bounds_emu), set_shape_text {slide, shape?|shape_id?, text} (slide = 1-based slide number as in \
         block.slide; shape = cNvPr name, shape_id = cNvPr id; newlines become paragraphs). \
         Selection protocol (optional): pass `selection` (slide/shape/shape_id/block_id/range),          `expected_digest` and `allowed_ops`; ops outside the selection or capability table are          rejected explicitly, the candidate is validated by Rust and committed atomically          (idempotent by op_id). Use doc_inspect to read the session backend, capabilities and          read-only reason. Call doc_save afterwards to write the disk."
    }

    fn input_schema(&self) -> Value {
        let op_properties = json!({
            "op_id": { "type": "string", "description": "Optional idempotency key; reuse on retry." },
            "base_revision": { "type": "string", "description": "Optional per-op override." },
            "kind": {
                "type": "string",
                "enum": [
                    "replace_text", "replace_office_blocks",
                    "set_cell", "set_formula", "apply_cells",
                    "insert_paragraph", "delete_paragraph", "delete_block",
                    "set_paragraph_style", "set_run_format", "set_table_cell",
                    "set_shape_text", "set_shape_bounds"
                ]
            },
            "text": { "type": "string", "description": "replace_text/insert_paragraph/set_table_cell/set_shape_text text (paragraph/shape text may contain newlines)." },
            "edits": {
                "type": "array",
                "description": "For replace_office_blocks: block edits.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "text"],
                    "properties": {
                        "id": { "type": "integer" },
                        "text": { "type": "string" }
                    }
                }
            },
            "sheet": { "description": "XLSX sheet name (string) or 1-based worksheet number (integer)." },
            "cell": { "type": "string", "description": "XLSX cell address, e.g. B2." },
            "value": { "description": "set_cell value: string, number (int/float) or boolean." },
            "formula": { "type": "string", "description": "set_formula formula, with or without leading =." },
            "cells": {
                "type": "array",
                "description": "apply_cells: batch of cell edits on one sheet; each item {cell, value|formula|blank, style?, styleReset?, sheet?}. A style-only item keeps stored content (writeValue=false).",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["cell"],
                    "properties": {
                        "cell": { "type": "string" },
                        "value": {},
                        "formula": { "type": "string" },
                        "blank": { "type": "boolean" },
                        "style": { "type": "object" },
                        "styleReset": { "type": "boolean" },
                        "sheet": {}
                    }
                }
            },
            "after_block_id": { "type": "string", "description": "insert_paragraph target: insert after this DOCX block_id." },
            "before_block_id": { "type": "string", "description": "insert_paragraph target: insert before this DOCX block_id." },
            "style": { "type": "string", "description": "insert_paragraph / set_paragraph_style style id such as Heading1 or Normal." },
            "block_id": { "type": "string", "description": "DOCX paragraph locator (stable block_id or legacy numeric id)." },
            "bold": { "type": "boolean" },
            "italic": { "type": "boolean" },
            "underline": { "description": "true/false or underline style (single, double, none, ...)." },
            "color": { "type": "string", "description": "RGB hex like FF0000 or auto." },
            "table": { "type": "integer", "description": "set_table_cell 0-based table index." },
            "row": { "type": "integer", "description": "set_table_cell 0-based row index." },
            "col": { "type": "integer", "description": "set_table_cell 0-based column index." },
            "slide": { "type": "integer", "description": "set_shape_text 1-based slide number." },
            "shape": { "type": "string", "description": "set_shape_text shape cNvPr name." },
            "x": {"type":"integer"}, "y": {"type":"integer"},
            "cx": {"type":"integer"}, "cy": {"type":"integer"},
            "shape_id": { "type": "integer", "description": "set_shape_text shape cNvPr id." }
        });
        let ops = json!({
            "type": "array",
            "minItems": 1,
            "description": "Ops to stage in order.",
            "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind"],
                "properties": op_properties
            }
        });
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["doc_id", "base_revision", "ops"],
            "properties": {
                "doc_id": { "type": "string", "description": "Document id from doc_open." },
                "base_revision": { "type": "string", "description": "view_revision the ops are based on." },
                "ops": ops,
                "selection": {
                    "type": "object",
                    "description": "Optional selection scope (unit slide/block/range/document, slide, shape, shape_id, block_id, sheet, range).",
                    "properties": {
                        "unit": { "type": "string" },
                        "block_id": { "type": "string" },
                        "slide": { "type": "integer" },
                        "shape": { "type": "string" },
                        "shape_id": { "type": "integer" },
                        "sheet": {},
                        "range": { "type": "string" }
                    }
                },
                "expected_digest": { "type": "string", "description": "Digest of the selected object/content expected by the selection." },
                "allowed_ops": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Allowed action names for this selection."
                }
            }
        })
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        doc_access(&self.documents, input["doc_id"].as_str().unwrap_or(""))
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: ApplyInput = parse_input!(input);
        if input.ops.is_empty() {
            return ToolOutput::error("ops must not be empty");
        }
        if input.base_revision.trim().is_empty() {
            return ToolOutput::error("base_revision must not be empty");
        }
        let ops_len = input.ops.len();
        let actor = current_actor();
        let mut ops = Vec::with_capacity(ops_len);
        for (index, raw) in input.ops.into_iter().enumerate() {
            let kind = match raw.kind.as_str() {
                "replace_text" => {
                    let Some(text) = raw.text else {
                        return ToolOutput::error("replace_text requires text");
                    };
                    DocOpKind::ReplaceText { text }
                }
                "replace_office_blocks" => {
                    let Some(edits) = raw.edits.filter(|edits| !edits.is_empty()) else {
                        return ToolOutput::error("replace_office_blocks requires non-empty edits");
                    };
                    DocOpKind::ReplaceOfficeBlocks { edits }
                }
                "set_cell" => {
                    let (Some(sheet), Some(cell), Some(value)) = (raw.sheet, raw.cell, raw.value)
                    else {
                        return ToolOutput::error("set_cell requires sheet, cell and value");
                    };
                    DocOpKind::SetCell { sheet, cell, value }
                }
                "set_formula" => {
                    let (Some(sheet), Some(cell), Some(formula)) =
                        (raw.sheet, raw.cell, raw.formula)
                    else {
                        return ToolOutput::error("set_formula requires sheet, cell and formula");
                    };
                    DocOpKind::SetFormula {
                        sheet,
                        cell,
                        formula,
                    }
                }
                "apply_cells" => {
                    let Some(sheet) = raw.sheet else {
                        return ToolOutput::error("apply_cells requires sheet");
                    };
                    let Some(cells) = raw.cells.filter(|list| !list.is_empty()) else {
                        return ToolOutput::error("apply_cells requires a non-empty cells list");
                    };
                    let edits: Vec<CellEdit> = cells
                        .into_iter()
                        .map(|cell| CellEdit {
                            cell: cell.cell,
                            value: cell.value,
                            formula: cell.formula,
                            blank: cell.blank.unwrap_or(false),
                            style: cell.style,
                            style_reset: cell.style_reset.unwrap_or(false),
                            sheet: cell.sheet,
                        })
                        .collect();
                    if let Err(error) =
                        harness_workspace::documents::xlsx_validate::validate_apply_cells(&edits)
                    {
                        return doc_error(error);
                    }
                    DocOpKind::ApplyCells { sheet, edits }
                }
                "insert_paragraph" => {
                    let Some(text) = raw.text else {
                        return ToolOutput::error("insert_paragraph requires text");
                    };
                    if raw.after_block_id.is_none() && raw.before_block_id.is_none() {
                        return ToolOutput::error(
                            "insert_paragraph requires after_block_id or before_block_id",
                        );
                    }
                    DocOpKind::InsertParagraph {
                        after_block_id: raw.after_block_id,
                        before_block_id: raw.before_block_id,
                        text,
                        style: raw.style,
                    }
                }
                "delete_paragraph" | "delete_block" => {
                    let Some(block_id) = raw.block_id else {
                        return ToolOutput::error("delete_paragraph requires block_id");
                    };
                    DocOpKind::DeleteParagraph { block_id }
                }
                "set_paragraph_style" => {
                    let (Some(block_id), Some(style)) = (raw.block_id, raw.style) else {
                        return ToolOutput::error(
                            "set_paragraph_style requires block_id and style",
                        );
                    };
                    DocOpKind::SetParagraphStyle { block_id, style }
                }
                "set_run_format" => {
                    let Some(block_id) = raw.block_id else {
                        return ToolOutput::error("set_run_format requires block_id");
                    };
                    DocOpKind::SetRunFormat {
                        block_id,
                        bold: raw.bold,
                        italic: raw.italic,
                        underline: raw.underline,
                        color: raw.color,
                    }
                }
                "set_table_cell" => {
                    let (Some(table), Some(row), Some(col), Some(text)) =
                        (raw.table, raw.row, raw.col, raw.text)
                    else {
                        return ToolOutput::error(
                            "set_table_cell requires table, row, col and text",
                        );
                    };
                    DocOpKind::SetTableCell {
                        table,
                        row,
                        col,
                        text,
                    }
                }
                "set_shape_bounds" => {
                    let (Some(slide), Some(shape_id), Some(x), Some(y), Some(cx), Some(cy)) =
                        (raw.slide, raw.shape_id, raw.x, raw.y, raw.cx, raw.cy)
                    else {
                        return ToolOutput::error(
                            "set_shape_bounds requires slide, shape_id, x, y, cx, cy",
                        );
                    };
                    DocOpKind::SetShapeBounds {
                        slide,
                        shape_id,
                        x,
                        y,
                        cx,
                        cy,
                    }
                }
                "set_shape_text" => {
                    let Some(slide) = raw.slide else {
                        return ToolOutput::error("set_shape_text requires slide");
                    };
                    let Some(text) = raw.text else {
                        return ToolOutput::error("set_shape_text requires text");
                    };
                    if raw.shape.is_none() && raw.shape_id.is_none() {
                        return ToolOutput::error("set_shape_text requires shape or shape_id");
                    }
                    DocOpKind::SetShapeText {
                        slide,
                        shape: raw.shape,
                        shape_id: raw.shape_id,
                        creation_id: None,
                        text,
                    }
                }
                other => {
                    return ToolOutput::error(format!(
                        "unsupported op kind `{other}` (expected replace_text, replace_office_blocks, set_cell, set_formula, insert_paragraph, delete_paragraph, set_paragraph_style, set_run_format, set_table_cell, set_shape_bounds or set_shape_text)"
                    ));
                }
            };
            let op_id = raw
                .op_id
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| format!("doc-{}-{index}", crate::util::random_token()));
            // First op defaults to the tool-level base_revision; later ops
            // without an override chain from the previous op in this batch.
            let base_revision = raw.base_revision.unwrap_or_else(|| {
                if index == 0 {
                    input.base_revision.clone()
                } else {
                    String::new()
                }
            });
            ops.push(DocOp {
                op_id,
                base_revision,
                actor: actor.clone(),
                timestamp: 0,
                kind,
            });
        }
        // Capability table: the UI and the agent share one backend per document
        // session, so unsupported actions are rejected here explicitly instead
        // of falling back to another writer.
        let doc_id = input.doc_id.clone();
        let inspect = match self.documents.inspect_doc(Some(&doc_id), None, None) {
            Ok(inspect) => inspect,
            Err(error) => return doc_error(error),
        };
        for op in &ops {
            let name = op_kind_name(&op.kind);
            if !inspect
                .capabilities
                .allowed_ops
                .iter()
                .any(|item| item == name)
            {
                let reason = inspect
                    .capabilities
                    .unsupported_ops
                    .iter()
                    .find(|item| item.op == name)
                    .map(|item| item.reason.clone())
                    .unwrap_or_else(|| format!("后端 {} 不支持 {name}", inspect.backend.as_str()));
                return doc_error(DocError::Unsupported(format!(
                    "后端 {} 不支持 {name}: {reason}",
                    inspect.backend.as_str()
                )));
            }
        }
        let mut selection = input.selection;
        let expected_digest = input.expected_digest;
        let allowed_ops = input.allowed_ops;
        let base_revision = input.base_revision;
        // XLSX ops (set_cell / set_formula / apply_cells on the restricted
        // Node engine) always run as a controlled transaction: derive the
        // selection scope from the batch when the caller did not pass one, so
        // the same scope/precheck path as the UI applies.
        let xlsx_batch = ops.iter().all(|op| {
            matches!(
                op.kind,
                DocOpKind::SetCell { .. }
                    | DocOpKind::SetFormula { .. }
                    | DocOpKind::ApplyCells { .. }
            )
        });
        if xlsx_batch && inspect.format == harness_workspace::documents::DocumentFormat::Xlsx {
            if selection.is_none() {
                if let Some(derived) = derive_xlsx_selection(&ops) {
                    selection = Some(derived);
                }
            }
        }
        // Submit the whole batch in one store transaction: validation failures
        // leave the session untouched instead of staging a partial prefix.
        if selection.is_some() || expected_digest.is_some() || allowed_ops.is_some() {
            for op in &mut ops {
                if op.base_revision.is_empty() {
                    op.base_revision = base_revision.clone();
                }
            }
            let store = self.documents.clone();
            let doc_id = doc_id.clone();
            let request = TxnRequest {
                ops,
                actions: Vec::new(),
                base_revision: Some(base_revision),
                selection,
                client_id: None,
                source: Some("agent".into()),
                backend: None,
                expected_digest,
                allowed_ops,
            };
            let committed = match store.transaction(&doc_id, request).await {
                Ok(result) => result,
                Err(error) => return doc_error(error),
            };
            if committed.snapshot.dirty {
                let absolute = self.documents.absolute(&committed.snapshot.path);
                crate::session::checkpoint::before_change(&absolute).await;
            }
            let mut value = summary(&committed.snapshot);
            value["staged_ops"] = json!(committed.snapshot.staged_ops.len());
            value["ops_submitted"] = json!(ops_len);
            value["replayed"] = json!(committed.replayed);
            value["candidate"] = json!(committed.result);
            return tool_json(value);
        }
        let store = self.documents.clone();
        let snapshot = match blocking_doc(move || store.apply(&doc_id, ops, None)).await {
            Ok(snapshot) => snapshot,
            Err(error) => return error,
        };
        if snapshot.dirty {
            let absolute = self.documents.absolute(&snapshot.path);
            crate::session::checkpoint::before_change(&absolute).await;
        }
        let mut value = summary(&snapshot);
        value["staged_ops"] = json!(snapshot.staged_ops.len());
        value["ops_submitted"] = json!(ops_len);
        tool_json(value)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveInput {
    doc_id: String,
    #[serde(default)]
    view_revision: Option<String>,
}

pub struct DocSaveTool {
    documents: Arc<DocumentStore>,
}

impl DocSaveTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocSaveTool {
    fn name(&self) -> &str {
        "doc_save"
    }

    fn description(&self) -> &str {
        "Save a document session to disk. Optionally pass view_revision to guard against a \
         newer staged view. On conflict returns structured conflict JSON (code \"conflict\", \
         base_revision, disk_revision) without overwriting disk; reload or resolve before saving."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["doc_id"],
            "properties": {
                "doc_id": { "type": "string", "description": "Document id from doc_open." },
                "view_revision": { "type": "string", "description": "Optional expected view_revision." }
            }
        })
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        doc_access(&self.documents, input["doc_id"].as_str().unwrap_or(""))
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: SaveInput = parse_input!(input);
        let store = self.documents.clone();
        let doc_id = input.doc_id.clone();
        let path = match store.path_of(&doc_id) {
            Ok(path) => path,
            Err(error) => return doc_error(error),
        };
        let absolute = store.absolute(&path);
        if store
            .snapshot(&doc_id, None)
            .is_ok_and(|snapshot| snapshot.dirty)
        {
            crate::session::checkpoint::before_change(&absolute).await;
        }
        match blocking_doc(move || store.save(&doc_id, None, input.view_revision.as_deref())).await
        {
            Ok(snapshot) => {
                if let Ok(bytes) = tokio::fs::read(&absolute).await {
                    crate::session::checkpoint::after_change(&absolute, &bytes);
                }
                tool_json(summary(&snapshot))
            }
            Err(error) => error,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveAsInput {
    doc_id: String,
    path: String,
}

pub struct DocSaveAsTool {
    documents: Arc<DocumentStore>,
}

impl DocSaveAsTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocSaveAsTool {
    fn name(&self) -> &str {
        "doc_save_as"
    }

    fn description(&self) -> &str {
        "Save a document session to a new workspace-relative path without overwriting existing \
         files (returns structured code \"exists\" if the target exists). The old session closes \
         and the new path becomes an open session in the result."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["doc_id", "path"],
            "properties": {
                "doc_id": { "type": "string", "description": "Document id from doc_open." },
                "path": { "type": "string", "description": "New workspace-relative target path." }
            }
        })
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        let source = doc_access(&self.documents, input["doc_id"].as_str().unwrap_or(""));
        let target = absolute_for(&self.documents, input["path"].as_str().unwrap_or(""));
        if input["path"].as_str().is_some() {
            file_access_for(&self.documents, &target)
        } else {
            source
        }
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: SaveAsInput = parse_input!(input);
        let target = match relative_path(&self.documents, &input.path) {
            Ok(path) => path,
            Err(error) => return error,
        };
        let absolute = self.documents.absolute(&target);
        crate::session::checkpoint::before_change(&absolute).await;
        let store = self.documents.clone();
        let doc_id = input.doc_id.clone();
        let target_for_save = target.clone();
        match blocking_doc(move || {
            store.resolve(&doc_id, ResolveAction::SaveAs(target_for_save), None)
        })
        .await
        {
            Ok(snapshot) => {
                if let Ok(bytes) = tokio::fs::read(&absolute).await {
                    crate::session::checkpoint::after_change(&absolute, &bytes);
                }
                tool_json(open_result(&snapshot))
            }
            Err(error) => error,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReloadInput {
    doc_id: String,
}

pub struct DocReloadTool {
    documents: Arc<DocumentStore>,
}

impl DocReloadTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocReloadTool {
    fn name(&self) -> &str {
        "doc_reload"
    }

    fn description(&self) -> &str {
        "Discard staged ops of a document session and reload the current disk file, returning the \
         latest disk_revision/view_revision. Use after a conflict or external change."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["doc_id"],
            "properties": {
                "doc_id": { "type": "string", "description": "Document id from doc_open." }
            }
        })
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        doc_access(&self.documents, input["doc_id"].as_str().unwrap_or(""))
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: ReloadInput = parse_input!(input);
        let store = self.documents.clone();
        let doc_id = input.doc_id;
        match blocking_doc(move || store.reload(&doc_id, None)).await {
            Ok(snapshot) => tool_json(open_result(&snapshot)),
            Err(error) => error,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectInput {
    #[serde(default)]
    doc_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

pub struct DocInspectTool {
    documents: Arc<DocumentStore>,
}

impl DocInspectTool {
    pub fn new(documents: Arc<DocumentStore>) -> Self {
        Self { documents }
    }
}

#[async_trait]
impl Tool for DocInspectTool {
    fn name(&self) -> &str {
        "doc_inspect"
    }

    fn description(&self) -> &str {
        "Inspect a document session (by doc_id) or a workspace path before editing: returns the \
         write backend (rust|node), capability table (allowed/unsupported ops with reasons), \
         read-only reason, engine availability, pending candidates, version history and \
         undo/redo availability. The web UI and the agent share the same session state."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "doc_id": { "type": "string", "description": "Open document session id." },
                "path": { "type": "string", "description": "Workspace-relative path to inspect without opening." }
            }
        })
    }

    fn read_only(&self) -> bool {
        true
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        if let Some(doc_id) = input["doc_id"].as_str() {
            return doc_access(&self.documents, doc_id);
        }
        if let Some(path) = input["path"].as_str() {
            return file_access_for(&self.documents, &absolute_for(&self.documents, path));
        }
        root_access(&self.documents)
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: InspectInput = parse_input!(input);
        if input.doc_id.is_none() && input.path.is_none() {
            return ToolOutput::error("doc_inspect requires doc_id or path");
        }
        let path = match input.path.as_deref() {
            Some(path) => match relative_path(&self.documents, path) {
                Ok(path) => Some(path),
                Err(error) => return error,
            },
            None => None,
        };
        let store = self.documents.clone();
        let doc_id = input.doc_id;
        match blocking_doc(move || store.inspect_doc(doc_id.as_deref(), path.as_deref(), None))
            .await
        {
            Ok(result) => tool_json(json!(result)),
            Err(error) => error,
        }
    }
}

/// Registers the document tools on `registry`. Called only when a
/// `DocumentStore` has been injected, so headless/CLI registries stay unchanged.
pub fn register(registry: &mut super::ToolRegistry, documents: Arc<DocumentStore>) {
    registry.register(DocOpenTool::new(documents.clone()));
    registry.register(DocListTool::new(documents.clone()));
    registry.register(DocReadTool::new(documents.clone()));
    registry.register(DocApplyTool::new(documents.clone()));
    registry.register(DocInspectTool::new(documents.clone()));
    registry.register(DocSaveTool::new(documents.clone()));
    registry.register(DocSaveAsTool::new(documents.clone()));
    registry.register(DocReloadTool::new(documents));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{FileTracker, ToolRegistry};
    use harness_workspace::files::Files;
    use std::io::Write;

    fn setup() -> (
        tempfile::TempDir,
        Arc<Files>,
        Arc<DocumentStore>,
        ToolRegistry,
        FileTracker,
    ) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "hello").unwrap();
        let files = Arc::new(Files::open(dir.path()).unwrap());
        let store = Arc::new(DocumentStore::new(files.clone()));
        let tracker = FileTracker::default();
        let mut registry = ToolRegistry::with_defaults(tracker.clone());
        registry.set_documents(store.clone());
        (dir, files, store, registry, tracker)
    }

    fn parse(output: &ToolOutput) -> Value {
        serde_json::from_str(&output.content)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", output.content))
    }

    fn package(part: &str, xml: &str) -> Vec<u8> {
        package_parts(&[(part, xml)])
    }

    fn package_parts(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for &(part, xml) in parts {
            writer
                .start_file(part, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(xml.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[tokio::test]
    async fn registers_seven_tools_and_run_flow_records_actor_and_saves() {
        let (dir, _files, store, registry, files) = setup();
        let names: Vec<&str> = registry.names().collect();
        for expected in [
            "doc_open",
            "doc_list",
            "doc_read",
            "doc_apply",
            "doc_save",
            "doc_save_as",
            "doc_reload",
        ] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
        assert!(registry.get("doc_discard").is_none());
        assert!(registry.get("doc_resolve").is_none());

        let open = registry.run("doc_open", json!({"path": "note.txt"})).await;
        assert!(!open.is_error, "{}", open.content);
        let opened = parse(&open);
        let doc_id = opened["doc_id"].as_str().unwrap().to_string();
        let view_revision = opened["view_revision"].as_str().unwrap().to_string();
        assert_eq!(opened["format"], "text");
        assert_eq!(opened["dirty"], false);
        assert!(opened["text_preview"].as_str().unwrap().contains("hello"));

        let applied = actor_scope(
            ActorContext {
                task: Some(7),
                turn: Some("turn-1".into()),
            },
            async {
                let applied = registry
                    .run(
                        "doc_apply",
                        json!({
                            "doc_id": doc_id,
                            "base_revision": view_revision,
                            "ops": [{"op_id": "op-1", "kind": "replace_text", "text": "agent body"}],
                        }),
                    )
                    .await;
                let read = registry.run("doc_read", json!({"doc_id": doc_id})).await;
                (applied, read)
            },
        )
        .await;
        assert!(!applied.0.is_error, "{}", applied.0.content);
        let applied_json = parse(&applied.0);
        assert_eq!(applied_json["dirty"], true);
        assert_eq!(applied_json["staged_ops"], 1);

        assert!(!applied.1.is_error, "{}", applied.1.content);
        let read_json = parse(&applied.1);
        assert_eq!(read_json["text"], "agent body");
        let staged = &read_json["staged_ops_detail"][0];
        assert_eq!(staged["op_id"], "op-1");
        assert_eq!(staged["actor"]["type"], "agent");
        assert_eq!(staged["actor"]["task"], 7);
        assert_eq!(staged["actor"]["turn"], "turn-1");
        assert!(staged["timestamp"].as_u64().unwrap() > 0);

        // Replaying the same op_id is idempotent even with the original base.
        let replay = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": doc_id,
                    "base_revision": opened["view_revision"],
                    "ops": [{"op_id": "op-1", "kind": "replace_text", "text": "ignored"}],
                }),
            )
            .await;
        assert!(!replay.is_error, "{}", replay.content);
        let replay_json = parse(&replay);
        assert_eq!(replay_json["view_revision"], applied_json["view_revision"]);
        assert_eq!(replay_json["staged_ops"], 1);

        let save = registry.run("doc_save", json!({"doc_id": doc_id})).await;
        assert!(!save.is_error, "{}", save.content);
        let saved = parse(&save);
        assert_eq!(saved["dirty"], false);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "agent body"
        );
        assert!(store.editor_changes().contains(&"note.txt".to_string()));
        assert_eq!(
            store.editor_original("note.txt").as_deref(),
            Some(b"hello".as_slice())
        );

        // Stale base on a new op reports structured revision_mismatch.
        let stale = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": doc_id,
                    "base_revision": opened["view_revision"],
                    "ops": [{"op_id": "op-stale", "kind": "replace_text", "text": "nope"}],
                }),
            )
            .await;
        assert!(stale.is_error);
        assert_eq!(parse(&stale)["code"], "revision_mismatch");

        // save_as never overwrites an existing file; a fresh target succeeds.
        std::fs::write(dir.path().join("existing.txt"), "keep").unwrap();
        let exists = registry
            .run(
                "doc_save_as",
                json!({"doc_id": doc_id, "path": "existing.txt"}),
            )
            .await;
        assert!(exists.is_error);
        assert_eq!(parse(&exists)["code"], "exists");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("existing.txt")).unwrap(),
            "keep"
        );
        let saved_as = registry
            .run("doc_save_as", json!({"doc_id": doc_id, "path": "copy.txt"}))
            .await;
        assert!(!saved_as.is_error, "{}", saved_as.content);
        let copy = parse(&saved_as);
        assert_eq!(copy["path"], "copy.txt");
        assert_ne!(copy["doc_id"], doc_id);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("copy.txt")).unwrap(),
            "agent body"
        );
        assert!(store.snapshot(&doc_id, None).is_err());

        let list = registry.run("doc_list", json!({})).await;
        assert!(!list.is_error, "{}", list.content);
        let listed = parse(&list);
        let docs = listed["documents"].as_array().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["path"], "copy.txt");

        // Reload discards staged ops and returns the disk revision.
        let copy_id = copy["doc_id"].as_str().unwrap().to_string();
        let copy_rev = copy["view_revision"].as_str().unwrap().to_string();
        let staged = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": copy_id,
                    "base_revision": copy_rev,
                    "ops": [{"op_id": "op-copy", "kind": "replace_text", "text": "staged"}],
                }),
            )
            .await;
        assert!(!staged.is_error, "{}", staged.content);
        let reload = registry.run("doc_reload", json!({"doc_id": copy_id})).await;
        assert!(!reload.is_error, "{}", reload.content);
        let reloaded = parse(&reload);
        assert_eq!(reloaded["dirty"], false);
        assert_eq!(reloaded["disk_revision"], copy_rev);
        assert_eq!(reloaded["text_preview"], "agent body");

        // After save_as closed the old note session, direct write works again
        // once the file is known to the FileTracker.
        files.record(&dir.path().join("note.txt"));
        let write = registry
            .run(
                "write",
                json!({
                    "path": dir.path().join("note.txt").to_string_lossy(),
                    "content": "direct now",
                }),
            )
            .await;
        assert!(!write.is_error, "{}", write.content);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "direct now"
        );
    }

    #[tokio::test]
    async fn write_edit_and_office_run_pack_are_refused_for_open_documents() {
        let (dir, _files, store, registry, files) = setup();
        let note = dir.path().join("note.txt");
        files.record(&note);
        let opened = parse(&registry.run("doc_open", json!({"path": "note.txt"})).await);
        let doc_id = opened["doc_id"].as_str().unwrap().to_string();

        let write = registry
            .run(
                "write",
                json!({"path": note.to_string_lossy(), "content": "overwritten"}),
            )
            .await;
        assert!(write.is_error);
        assert!(
            write.content.contains("doc_read") && write.content.contains("document session"),
            "{}",
            write.content
        );
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "hello");

        let edit = registry
            .run(
                "edit",
                json!({
                    "path": note.to_string_lossy(),
                    "old_string": "hello",
                    "new_string": "changed",
                }),
            )
            .await;
        assert!(edit.is_error);
        assert!(edit.content.contains("doc_apply"), "{}", edit.content);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "hello");

        let run = registry
            .run(
                "office",
                json!({
                    "action": "run",
                    "runtime": "python",
                    "code": "print('never runs')",
                    "output_path": note.to_string_lossy(),
                }),
            )
            .await;
        assert!(run.is_error);
        assert!(run.content.contains("doc_save"), "{}", run.content);

        let pack = registry
            .run(
                "office",
                json!({
                    "action": "pack",
                    "input_dir": dir.path().to_string_lossy(),
                    "output_path": note.to_string_lossy(),
                }),
            )
            .await;
        assert!(pack.is_error);
        assert!(pack.content.contains("doc_apply"), "{}", pack.content);

        // Closing the clean session restores direct edit access.
        store.close(&doc_id).unwrap();
        files.record(&note);
        let edit = registry
            .run(
                "edit",
                json!({
                    "path": note.to_string_lossy(),
                    "old_string": "hello",
                    "new_string": "changed",
                }),
            )
            .await;
        assert!(!edit.is_error, "{}", edit.content);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "changed");

        // A dirty open document is refused as well.
        let reopened = parse(&registry.run("doc_open", json!({"path": "note.txt"})).await);
        let reopened_id = reopened["doc_id"].as_str().unwrap().to_string();
        let applied = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": reopened_id,
                    "base_revision": reopened["view_revision"],
                    "ops": [{"op_id": "dirty-1", "kind": "replace_text", "text": "staged"}],
                }),
            )
            .await;
        assert!(!applied.is_error, "{}", applied.content);
        let edit = registry
            .run(
                "edit",
                json!({
                    "path": note.to_string_lossy(),
                    "old_string": "changed",
                    "new_string": "direct",
                }),
            )
            .await;
        assert!(edit.is_error, "{}", edit.content);
        assert!(edit.content.contains("doc_read"), "{}", edit.content);
    }

    #[tokio::test]
    async fn office_blocks_flow_and_read_only_format_errors() {
        let (dir, files, store, registry, _) = setup();
        let docx_xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p></w:body></w:document>"#;
        std::fs::write(
            dir.path().join("test.docx"),
            package("word/document.xml", docx_xml),
        )
        .unwrap();
        let opened = parse(&registry.run("doc_open", json!({"path": "test.docx"})).await);
        let doc_id = opened["doc_id"].as_str().unwrap().to_string();
        assert_eq!(opened["format"], "docx");
        assert_eq!(opened["block_count"], 1);
        let applied = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": doc_id,
                    "base_revision": opened["view_revision"],
                    "ops": [{
                        "op_id": "office-1",
                        "kind": "replace_office_blocks",
                        "edits": [{"id": 0, "text": "new text"}],
                    }],
                }),
            )
            .await;
        assert!(!applied.is_error, "{}", applied.content);
        let save = registry.run("doc_save", json!({"doc_id": doc_id})).await;
        assert!(!save.is_error, "{}", save.content);
        let reopened = store.open("test.docx", None).unwrap();
        assert_eq!(reopened.blocks.unwrap()[0].text, "new text");
        assert!(!store.editor_changes().is_empty());
        let _ = files;

        // docm is read-only preview: opening it as a document session is refused.
        std::fs::write(
            dir.path().join("macro.docm"),
            package("word/document.xml", docx_xml),
        )
        .unwrap();
        let read_only = registry
            .run("doc_open", json!({"path": "macro.docm"}))
            .await;
        assert!(read_only.is_error);
        assert_eq!(parse(&read_only)["code"], "unsupported_format");
    }

    #[tokio::test]
    async fn without_document_store_tools_are_absent_and_writes_still_work() {
        let dir = tempfile::tempdir().unwrap();
        let tracker = FileTracker::default();
        let mut registry = ToolRegistry::with_defaults(tracker.clone());
        assert!(registry.get("doc_open").is_none());
        let target = dir.path().join("plain.txt");
        let write = registry
            .run(
                "write",
                json!({"path": target.to_string_lossy(), "content": "ok"}),
            )
            .await;
        assert!(!write.is_error, "{}", write.content);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "ok");
        let _ = tracker;
    }

    #[tokio::test]
    async fn doc_apply_batch_is_atomic_and_chains_default_revisions() {
        let (dir, _files, store, registry, _files_tracker) = setup();
        let opened = parse(&registry.run("doc_open", json!({"path": "note.txt"})).await);
        let doc_id = opened["doc_id"].as_str().unwrap().to_string();
        let base = opened["view_revision"].as_str().unwrap().to_string();

        // A failing second op must not leave the first op staged or dirty.
        let failed = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": doc_id,
                    "base_revision": base,
                    "ops": [
                        {"op_id": "batch-1", "kind": "replace_text", "text": "first"},
                        {"op_id": "batch-2", "base_revision": "stale", "kind": "replace_text", "text": "second"},
                    ],
                }),
            )
            .await;
        assert!(failed.is_error);
        assert_eq!(parse(&failed)["code"], "revision_mismatch");
        let snap = store.snapshot(&doc_id, None).unwrap();
        assert_eq!(snap.view_revision, base);
        assert!(!snap.dirty);
        assert!(snap.staged_ops.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "hello"
        );

        // Two ops without per-op base override chain from the preceding revision.
        let applied = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": doc_id,
                    "base_revision": base,
                    "ops": [
                        {"op_id": "batch-1", "kind": "replace_text", "text": "first"},
                        {"op_id": "batch-2", "kind": "replace_text", "text": "second"},
                    ],
                }),
            )
            .await;
        assert!(!applied.is_error, "{}", applied.content);
        let applied_json = parse(&applied);
        assert_eq!(applied_json["staged_ops"], 2);
        let snap = store.snapshot(&doc_id, None).unwrap();
        assert_eq!(snap.text.as_deref(), Some("second"));
        let staged = snap.staged_ops;
        assert_eq!(staged.len(), 2);
        assert_eq!(staged[0].op_id, "batch-1");
        assert_eq!(staged[0].base_revision, base);
        assert_eq!(staged[1].op_id, "batch-2");
        assert_eq!(
            staged[1].base_revision,
            harness_workspace::files::digest(b"first")
        );
    }

    #[tokio::test]
    async fn doc_apply_supports_semantic_office_ops_and_reports_block_locators() {
        let (dir, _files, _store, registry, _) = setup();
        let docx_xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        std::fs::write(
            dir.path().join("doc.docx"),
            package("word/document.xml", docx_xml),
        )
        .unwrap();
        let opened = parse(&registry.run("doc_open", json!({"path": "doc.docx"})).await);
        let block_id = opened["blocks_preview"][0]["block_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(block_id.starts_with("p-"));
        let applied = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": opened["doc_id"],
                    "base_revision": opened["view_revision"],
                    "ops": [{
                        "op_id": "sem-1",
                        "kind": "insert_paragraph",
                        "after_block_id": block_id,
                        "text": "inserted",
                        "style": "Heading1",
                    }],
                }),
            )
            .await;
        assert!(!applied.is_error, "{}", applied.content);
        let read = parse(
            &registry
                .run("doc_read", json!({"doc_id": opened["doc_id"]}))
                .await,
        );
        assert_eq!(read["blocks"][1]["text"], "inserted");
        assert_eq!(read["blocks"][1]["style"], "Heading1");

        let xlsx_xml = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#;
        std::fs::write(
            dir.path().join("book.xlsx"),
            package_parts(&[
                ("xl/workbook.xml", r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
                ("xl/_rels/workbook.xml.rels", r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#),
                ("xl/worksheets/sheet1.xml", xlsx_xml),
            ]),
        )
        .unwrap();
        let book = parse(&registry.run("doc_open", json!({"path": "book.xlsx"})).await);
        let cell = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": book["doc_id"],
                    "base_revision": book["view_revision"],
                    "ops": [{"op_id": "cell-1", "kind": "set_cell", "sheet": 1, "cell": "B2", "value": 2.5}],
                }),
            )
            .await;
        assert!(!cell.is_error, "{}", cell.content);
        let cell_json = parse(&cell);
        let formula = registry
            .run(
                "doc_apply",
                json!({
                    "doc_id": book["doc_id"],
                    "base_revision": cell_json["view_revision"],
                    "ops": [{"op_id": "formula-1", "kind": "set_formula", "sheet": 1, "cell": "C1", "formula": "=A1*2"}],
                }),
            )
            .await;
        assert!(!formula.is_error, "{}", formula.content);
        let saved = registry
            .run("doc_save", json!({"doc_id": book["doc_id"]}))
            .await;
        assert!(!saved.is_error, "{}", saved.content);
        let snapshot = _store.open("book.xlsx", None).unwrap();
        let blocks = snapshot.blocks.unwrap();
        assert!(
            blocks
                .iter()
                .any(|block| block.cell.as_deref() == Some("B2") && block.text == "2.5")
        );
        assert!(
            blocks
                .iter()
                .any(|block| block.cell.as_deref() == Some("C1")
                    && block.formula.as_deref() == Some("A1*2"))
        );
    }
}
