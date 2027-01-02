//! Persistent per-document op log stored outside the workspace:
//! `~/.harness/document-ops/<workspace_id>/<doc_id>.json`.
//! Records are metadata + bounded summaries (never full op payloads), so the
//! recovery draft envelope stays within its own 8 MiB budget. Files are 0600,
//! a workspace keeps at most 256 logs, each doc at most 500 records / 1 MiB,
//! and logs older than 30 days are pruned (same TTL as drafts).
use crate::documents::{Actor, DocOp, DocOpKind};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_OPS_PER_DOC: usize = 500;
pub const MAX_OPLOG_BYTES: usize = 1024 * 1024;
pub const MAX_OPLOGS_PER_WORKSPACE: usize = 256;
pub const OPLOG_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const MAX_SUMMARY_CHARS: usize = 240;
const PREVIEW_CHARS: usize = 80;
const VERSION: u32 = 1;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpRecord {
    pub op_id: String,
    pub base_revision: String,
    #[serde(default)]
    pub actor: Actor,
    pub timestamp: u64,
    #[serde(default)]
    pub saved: bool,
    #[serde(default)]
    pub summary: String,
}

impl OpRecord {
    pub fn from_op(op: &DocOp, saved: bool) -> Self {
        Self {
            op_id: op.op_id.clone(),
            base_revision: op.base_revision.clone(),
            actor: op.actor.clone(),
            timestamp: op.timestamp,
            saved,
            summary: summarize(&op.kind),
        }
    }
}

/// Bounded description of an op: enough to audit what changed without storing
/// potentially multi-megabyte document bodies in the log.
pub fn summarize(kind: &DocOpKind) -> String {
    let raw = match kind {
        DocOpKind::ReplaceText { text } => {
            let preview: String = text.chars().take(PREVIEW_CHARS).collect();
            let preview = preview
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>();
            format!(
                "replace_text: {} chars, preview={:?}",
                text.chars().count(),
                preview
            )
        }
        DocOpKind::ReplaceOfficeBlocks { edits } => {
            let ids = edits
                .iter()
                .take(12)
                .map(|edit| edit.id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let more = if edits.len() > 12 { ",…" } else { "" };
            format!(
                "replace_office_blocks: {} edits, ids=[{ids}{more}]",
                edits.len()
            )
        }
        DocOpKind::SetCell { sheet, cell, value } => {
            format!("set_cell: {sheet:?}!{cell} = {value:?}")
        }
        DocOpKind::SetFormula {
            sheet,
            cell,
            formula,
        } => {
            let preview: String = formula.chars().take(PREVIEW_CHARS).collect();
            format!("set_formula: {sheet:?}!{cell} = {preview:?}")
        }
        DocOpKind::ApplyCells { sheet, edits } => {
            let cells = edits
                .iter()
                .take(8)
                .map(|edit| edit.cell.clone())
                .collect::<Vec<_>>()
                .join(",");
            let more = if edits.len() > 8 { ",…" } else { "" };
            format!(
                "apply_cells: {sheet:?} {} edits [{cells}{more}]",
                edits.len()
            )
        }
        DocOpKind::InsertParagraph {
            after_block_id,
            before_block_id,
            text,
            style,
        } => {
            let preview: String = text.chars().take(PREVIEW_CHARS).collect();
            format!(
                "insert_paragraph: after={after_block_id:?} before={before_block_id:?} style={style:?} text={preview:?}"
            )
        }
        DocOpKind::DeleteParagraph { block_id } => format!("delete_paragraph: {block_id}"),
        DocOpKind::SetParagraphStyle { block_id, style } => {
            format!("set_paragraph_style: {block_id} -> {style}")
        }
        DocOpKind::SetRunFormat {
            block_id,
            bold,
            italic,
            underline,
            color,
        } => {
            format!(
                "set_run_format: {block_id} bold={bold:?} italic={italic:?} underline={underline:?} color={color:?}"
            )
        }
        DocOpKind::SetTableCell {
            table,
            row,
            col,
            text,
        } => {
            let preview: String = text.chars().take(PREVIEW_CHARS).collect();
            format!("set_table_cell: [{table},{row},{col}] = {preview:?}")
        }
        DocOpKind::SetShapeBounds {
            slide,
            shape_id,
            x,
            y,
            cx,
            cy,
        } => format!("set_shape_bounds: slide={slide} shape_id={shape_id} {x},{y} {cx}x{cy}"),
        DocOpKind::SetShapeText {
            slide,
            shape,
            shape_id,
            text,
            ..
        } => {
            let preview: String = text.chars().take(PREVIEW_CHARS).collect();
            format!(
                "set_shape_text: slide={slide} shape={shape:?} shape_id={shape_id:?} text={preview:?}"
            )
        }
        DocOpKind::SetTransform {
            slide,
            shape_id,
            creation_id,
            x,
            y,
            cx,
            cy,
            ..
        } => format!(
            "set_transform: slide={slide} shape_id={shape_id:?} creation_id={creation_id:?} {x},{y} {cx}x{cy}"
        ),
        DocOpKind::SetFont {
            slide,
            shape_id,
            creation_id,
            font_size_pt,
            ..
        } => format!(
            "set_font: slide={slide} shape_id={shape_id:?} creation_id={creation_id:?} size={font_size_pt:?}"
        ),
        DocOpKind::ReorderElement {
            slide,
            shape_id,
            creation_id,
            dir,
            ..
        } => format!(
            "reorder_element: slide={slide} shape_id={shape_id:?} creation_id={creation_id:?} dir={dir}"
        ),
        DocOpKind::SetShapeRuns {
            slide,
            shape_id,
            creation_id,
            paragraphs,
            ..
        } => format!(
            "set_shape_runs: slide={slide} shape_id={shape_id:?} creation_id={creation_id:?} paragraphs={}",
            paragraphs.len()
        ),
        DocOpKind::AddElement {
            slide,
            element,
            offset,
            ..
        } => format!("add_element: slide={slide} kind={element} offset={offset:?}"),
        DocOpKind::DuplicateSlide { slide } => format!("duplicate_slide: slide={slide}"),
        DocOpKind::DeleteSlide { slide } => format!("delete_slide: slide={slide}"),
        DocOpKind::AddBlankSlide { slide } => format!("add_blank_slide: slide={slide}"),
        DocOpKind::MoveSlide { slide, to } => format!("move_slide: slide={slide} to={to}"),
        DocOpKind::DocxReplaceRange {
            block_id,
            start,
            end,
            replacement,
            ..
        } => {
            let preview: String = replacement.chars().take(PREVIEW_CHARS).collect();
            format!("replace_text_range: {block_id} [{start}..{end}] = {preview:?}")
        }
        DocOpKind::DocxFormatRange {
            block_id,
            start,
            end,
            bold,
            italic,
            underline,
            color,
            ..
        } => {
            format!(
                "format_text_range: {block_id} [{start}..{end}] b={bold:?} i={italic:?} u={underline:?} c={color:?}"
            )
        }
        DocOpKind::DocxSetRuns { block_id, runs, .. } => {
            format!("replace_paragraph_runs: {block_id} runs={}", runs.len())
        }
        DocOpKind::DocxMergeParagraphs {
            into_block_id,
            block_id,
        } => {
            format!("merge_paragraphs: {block_id} into {into_block_id}")
        }
        DocOpKind::DocxImageSize {
            block_id,
            width_px,
            height_px,
        } => {
            format!("set_image_size: {block_id} {width_px}x{height_px}px")
        }
        DocOpKind::DocxSplitParagraph { block_id, at, .. } => {
            format!("split_paragraph: {block_id} at {at}")
        }
        DocOpKind::DocxTableCellRuns {
            block_id,
            row,
            col,
            paras,
        } => {
            format!(
                "replace_table_cell_runs: {block_id} ({row},{col}) paras={}",
                paras.len()
            )
        }
        DocOpKind::DocxTableRows {
            block_id,
            action,
            index,
            ..
        } => {
            format!("table_edit: {block_id} {action} @{index}")
        }
        DocOpKind::DocxParagraphList {
            block_id,
            list_kind,
            num_id,
            ilvl,
        } => {
            format!(
                "replace_paragraph_list: {block_id} kind={list_kind:?} num={num_id:?} ilvl={ilvl}"
            )
        }
    };
    if raw.chars().count() <= MAX_SUMMARY_CHARS {
        raw
    } else {
        let mut out: String = raw.chars().take(MAX_SUMMARY_CHARS - 1).collect();
        out.push('…');
        out
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct OpLogFile {
    version: u32,
    doc_id: String,
    #[serde(default)]
    path: String,
    updated_at: u64,
    #[serde(default)]
    ops: Vec<OpRecord>,
}

#[derive(Clone, Debug)]
pub struct OpLogStore {
    root: PathBuf,
}

fn valid_doc_id(doc_id: &str) -> bool {
    !doc_id.is_empty()
        && doc_id.len() <= 64
        && doc_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl OpLogStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure_root(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("无法创建 op log 目录: {}", self.root.display()))?;
        let _ = fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700));
        Ok(())
    }

    pub fn file(&self, doc_id: &str) -> Result<PathBuf> {
        ensure!(valid_doc_id(doc_id), "无效的文档编号");
        Ok(self.root.join(format!("{doc_id}.json")))
    }

    fn read_file(&self, doc_id: &str) -> Option<OpLogFile> {
        let path = self.file(doc_id).ok()?;
        let meta = fs::metadata(&path).ok()?;
        if meta.len() > (MAX_OPLOG_BYTES * 2) as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        OpenOptions::new()
            .read(true)
            .open(&path)
            .ok()?
            .take((MAX_OPLOG_BYTES * 2) as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        let log: OpLogFile = serde_json::from_slice(&bytes).ok()?;
        (log.version == VERSION && log.doc_id == doc_id).then_some(log)
    }

    fn write_file(&self, log: &OpLogFile) -> Result<()> {
        self.ensure_root()?;
        let file = self.file(&log.doc_id)?;
        let mut log = log.clone();
        // Trim oldest entries (front of the append-ordered list) until both the
        // record count and serialized byte budget are satisfied.
        if log.ops.len() > MAX_OPS_PER_DOC {
            let excess = log.ops.len() - MAX_OPS_PER_DOC;
            log.ops.drain(0..excess);
        }
        loop {
            let encoded = serde_json::to_vec(&log)?;
            if encoded.len() <= MAX_OPLOG_BYTES || log.ops.is_empty() {
                let tmp = self.root.join(format!(
                    ".tmp-{}-{}",
                    std::process::id(),
                    SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
                ));
                let result = (|| -> Result<()> {
                    let mut handle = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&tmp)?;
                    handle.write_all(&encoded)?;
                    handle.sync_all()?;
                    fs::rename(&tmp, &file)?;
                    Ok(())
                })();
                if result.is_err() {
                    let _ = fs::remove_file(&tmp);
                }
                result?;
                break;
            }
            log.ops.remove(0);
        }
        Ok(())
    }

    /// Appends records, merging by op_id (existing saved=true is never
    /// downgraded). Corrupt/missing logs start fresh and are overwritten.
    pub fn append(&self, doc_id: &str, path: &str, records: &[OpRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut log = self.read_file(doc_id).unwrap_or(OpLogFile {
            version: VERSION,
            doc_id: doc_id.to_owned(),
            path: path.to_owned(),
            updated_at: now_ms(),
            ops: Vec::new(),
        });
        log.path = path.to_owned();
        log.updated_at = now_ms();
        for record in records {
            if let Some(existing) = log.ops.iter_mut().find(|op| op.op_id == record.op_id) {
                let was_saved = existing.saved;
                *existing = record.clone();
                existing.saved |= was_saved;
            } else {
                log.ops.push(record.clone());
            }
        }
        self.write_file(&log)
    }

    pub fn load(&self, doc_id: &str) -> Option<Vec<OpRecord>> {
        self.read_file(doc_id).map(|log| log.ops)
    }

    pub fn seen_ids(&self, doc_id: &str) -> HashSet<String> {
        self.load(doc_id)
            .map(|ops| ops.into_iter().map(|op| op.op_id).collect())
            .unwrap_or_default()
    }

    pub fn mark_saved(&self, doc_id: &str, op_ids: &[String]) -> Result<()> {
        if op_ids.is_empty() {
            return Ok(());
        }
        let Some(mut log) = self.read_file(doc_id) else {
            return Ok(());
        };
        let ids: HashSet<&str> = op_ids.iter().map(String::as_str).collect();
        let mut changed = false;
        for op in &mut log.ops {
            if ids.contains(op.op_id.as_str()) && !op.saved {
                op.saved = true;
                changed = true;
            }
        }
        if changed {
            log.updated_at = now_ms();
            self.write_file(&log)?;
        }
        Ok(())
    }

    /// Removes unsaved (staged-but-never-committed) records and returns the op
    /// ids of the remaining saved records.
    pub fn drop_unsaved(&self, doc_id: &str) -> Result<HashSet<String>> {
        let Some(mut log) = self.read_file(doc_id) else {
            return Ok(HashSet::new());
        };
        let before = log.ops.len();
        log.ops.retain(|op| op.saved);
        let saved = log.ops.iter().map(|op| op.op_id.clone()).collect();
        if log.ops.len() != before {
            if log.ops.is_empty() {
                let _ = self.remove(doc_id);
            } else {
                log.updated_at = now_ms();
                self.write_file(&log)?;
            }
        }
        Ok(saved)
    }

    pub fn remove(&self, doc_id: &str) -> Result<()> {
        let file = self.file(doc_id)?;
        match fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn prune(&self) -> Result<()> {
        if !self.root.exists() {
            return Ok(());
        }
        let now = now_ms();
        let mut entries: Vec<(u64, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.ends_with(".json") {
                if name.starts_with(".tmp-") {
                    if let Ok(meta) = entry.metadata() {
                        if let Ok(modified) = meta.modified() {
                            if modified
                                .elapsed()
                                .map(|d| d.as_secs() > 3600)
                                .unwrap_or(false)
                            {
                                let _ = fs::remove_file(&path);
                            }
                        }
                    }
                }
                continue;
            }
            let Some(doc_id) = name.strip_suffix(".json") else {
                continue;
            };
            let Some(log) = self.read_file(doc_id) else {
                let _ = fs::remove_file(&path);
                continue;
            };
            let expired = log.updated_at == 0 || log.updated_at.saturating_add(OPLOG_TTL_MS) < now;
            if expired {
                let _ = fs::remove_file(&path);
            } else {
                entries.push((log.updated_at, path));
            }
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, path) in entries.into_iter().skip(MAX_OPLOGS_PER_WORKSPACE) {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn record(id: &str, timestamp: u64, saved: bool) -> OpRecord {
        OpRecord {
            op_id: id.into(),
            base_revision: "base".into(),
            actor: Actor::default(),
            timestamp,
            saved,
            summary: "replace_text: 5 chars".into(),
        }
    }

    #[test]
    fn roundtrip_permissions_and_corrupt_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let store = OpLogStore::new(dir.path().join("ops"));
        store
            .append(
                "doc1",
                "note.txt",
                &[record("o1", 10, false), record("o2", 20, false)],
            )
            .unwrap();
        let file = store.file("doc1").unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let loaded = store.load("doc1").unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(store.seen_ids("doc1").contains("o1"));
        store.mark_saved("doc1", &["o1".to_string()]).unwrap();
        let loaded = store.load("doc1").unwrap();
        assert!(loaded[0].saved);
        assert!(!loaded[1].saved);
        let saved = store.drop_unsaved("doc1").unwrap();
        assert_eq!(saved, HashSet::from(["o1".to_string()]));
        assert_eq!(store.load("doc1").unwrap().len(), 1);

        // Appending after a corrupt file overwrites it cleanly.
        fs::write(&file, b"{broken").unwrap();
        assert!(store.load("doc1").is_none());
        store
            .append("doc1", "note.txt", &[record("o3", 30, false)])
            .unwrap();
        assert_eq!(store.load("doc1").unwrap()[0].op_id, "o3");
        store.remove("doc1").unwrap();
        assert!(store.load("doc1").is_none());
        assert!(store.file("../evil").is_err());
    }

    #[test]
    fn prunes_old_records_oversized_entries_expired_logs_and_workspace_count() {
        let dir = tempfile::tempdir().unwrap();
        let store = OpLogStore::new(dir.path().join("ops"));
        store.ensure_root().unwrap();
        let mut ops: Vec<OpRecord> = (0..(MAX_OPS_PER_DOC + 12))
            .map(|i| record(&format!("o{i}"), i as u64 + 1, false))
            .collect();
        // Inflate summaries so the byte budget also triggers.
        for op in &mut ops {
            op.summary = "x".repeat(MAX_SUMMARY_CHARS);
        }
        store.append("doc1", "note.txt", &ops).unwrap();
        let file = store.file("doc1").unwrap();
        assert!(fs::metadata(&file).unwrap().len() as usize <= MAX_OPLOG_BYTES);
        let loaded = store.load("doc1").unwrap();
        assert!(loaded.len() <= MAX_OPS_PER_DOC);
        assert_eq!(
            loaded.last().unwrap().op_id,
            format!("o{}", MAX_OPS_PER_DOC + 11)
        );

        // Expired log is pruned on scan.
        for i in 0..(MAX_OPLOGS_PER_WORKSPACE as u64 + 5) {
            let mut log = OpLogFile {
                version: VERSION,
                doc_id: format!("d{i:03}"),
                path: format!("f{i}.txt"),
                updated_at: now_ms() - i * 1000,
                ops: vec![record("x", 1, true)],
            };
            log.doc_id = format!("d{i:03}");
            store.write_file(&log).unwrap();
        }
        let expired = OpLogFile {
            version: VERSION,
            doc_id: "expired".into(),
            path: "e.txt".into(),
            updated_at: 1,
            ops: vec![record("x", 1, true)],
        };
        store.write_file(&expired).unwrap();
        store.prune().unwrap();
        assert!(store.load("expired").is_none());
        let count = fs::read_dir(store.root())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
            .count();
        assert!(count <= MAX_OPLOGS_PER_WORKSPACE);
        assert!(store.load("d000").is_some());
    }

    #[test]
    fn summaries_are_bounded_and_never_store_full_text() {
        let huge = "a".repeat(1024 * 1024);
        let summary = summarize(&DocOpKind::ReplaceText { text: huge.clone() });
        assert!(summary.chars().count() <= MAX_SUMMARY_CHARS);
        assert!(!summary.contains(&huge));
        assert!(summary.contains(&format!("{} chars", huge.len())));
        let summary = summarize(&DocOpKind::ReplaceOfficeBlocks {
            edits: (0..1000)
                .map(|id| crate::documents::OfficeEdit {
                    id,
                    text: "value".into(),
                })
                .collect(),
        });
        assert!(summary.chars().count() <= MAX_SUMMARY_CHARS);
        assert!(summary.contains("1000 edits"));
    }
}
