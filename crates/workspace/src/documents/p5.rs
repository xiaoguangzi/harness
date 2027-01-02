//! P5 release, compatibility, offline deployment and rollback primitives.
//!
//! The document store keeps the existing P1–P4 semantics; this module adds:
//!
//! * Rollback records + a small persisted log (newest last) so the UI/API can
//!   explain what was rolled back, which draft was pinned, and where a
//!   recovery copy was written.
//! * Recovery copies: when a draft/candidate/snapshot cannot be restored, the
//!   original file on disk is never touched and the unreadable/stale bytes are
//!   preserved as a sibling `*.recovery-<stamp>.<ext>` copy.
//! * Publication digest verification helpers shared by the artifacts archive.
//! * Compatibility notes for upgrading/downgrading old draft/op-log envelopes.
//!
//! No publication snapshot is stored twice: `crates/server/src/web/artifacts.rs`
//! is the single publication store and uses these helpers to bind a SHA-256
//! digest and quality report to each immutable snapshot.

use super::capabilities::WriteBackend;
use super::{DocumentFormat, normalize_path};
use crate::files::{self, Files};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Timestamp `YYYYMMDD-HHMMSS` (UTC) used in recovery-copy names.
pub fn stamp_utc(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { year + 1 } else { year };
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

/// Workspace-relative path for a recovery copy next to `path`:
/// `dir/stem.recovery-<stamp>[-n].ext`.
pub fn recovery_copy_path(path: &str, ms: u64, suffix: usize) -> String {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let (stem, ext) = match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    };
    let stamp = stamp_utc(ms);
    let extra = if suffix == 0 {
        String::new()
    } else {
        format!("-{suffix}")
    };
    let base = format!("{stem}.recovery-{stamp}{extra}{ext}");
    if folder.is_empty() {
        base
    } else {
        format!("{folder}/{base}")
    }
}

/// Writes `bytes` to a new recovery copy (create-only, atomic sibling temp +
/// rename, never overwriting an existing path). Returns the workspace-relative
/// path of the copy.
pub fn write_recovery_copy(
    files: &Files,
    path: &str,
    bytes: &[u8],
    ms: u64,
) -> Result<String, super::DocError> {
    let path = normalize_path(path)?;
    for suffix in 0..100usize {
        let candidate = recovery_copy_path(&path, ms, suffix);
        match files.write(&candidate, bytes, None) {
            Ok(()) => return Ok(candidate),
            Err(error) if files::is_exists(&error) => continue,
            Err(error) => {
                return Err(super::DocError::Internal(format!(
                    "无法写入恢复副本: {error}"
                )));
            }
        }
    }
    Err(super::DocError::Internal(
        "无法写入恢复副本: 同名副本过多".into(),
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RollbackAction {
    /// Reopen a session on the legacy Rust write backend.
    LegacyBackend,
    /// Format-level stop: disable the restricted Node writeback for a format.
    DisableNodeWriteback,
    /// Restore the safe default switch state for a format.
    ResetFormatSwitch,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RollbackRecord {
    pub id: String,
    pub timestamp: u64,
    pub action: RollbackAction,
    pub format: String,
    pub path: Option<String>,
    pub doc_id: Option<String>,
    pub from_backend: Option<WriteBackend>,
    pub to_backend: Option<WriteBackend>,
    /// Revision of the view bytes at the moment of the rollback.
    pub revision: Option<String>,
    /// Draft id pinned before switching (if one existed/was written).
    pub pinned_draft: Option<String>,
    /// Recovery copy written when a snapshot/candidate could not be restored.
    pub recovery_copy: Option<String>,
    /// Whether the session was reopened on the new backend.
    pub reopened: bool,
    pub reason: String,
    /// True when the switch transition was refused because the session was
    /// active (dirty/pending); the draft was pinned instead.
    pub refused_active: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RollbackLogFile {
    pub schema: String,
    pub workspace_id: String,
    #[serde(default)]
    pub records: Vec<RollbackRecord>,
}

pub const MAX_ROLLBACK_RECORDS: usize = 200;
const ROLLBACK_SCHEMA: &str = "harness-office-rollbacks/1";

/// Persisted (or in-memory when no root is configured) rollback log.
#[derive(Clone, Debug, Default)]
pub struct RollbackLog {
    root: Option<PathBuf>,
    workspace_id: String,
    records: Vec<RollbackRecord>,
}

impl RollbackLog {
    pub fn new(workspace_id: String) -> Self {
        Self {
            root: None,
            workspace_id,
            records: Vec::new(),
        }
    }

    pub fn with_root(mut self, root: PathBuf) -> Self {
        self.workspace_id = self.workspace_id.clone();
        let _ = fs::create_dir_all(&root);
        self.root = Some(root);
        if let Some(records) = self.load_disk() {
            self.records = records;
        }
        self
    }

    fn file(&self) -> Option<PathBuf> {
        let root = self.root.as_ref()?;
        let clean: String = self
            .workspace_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        Some(root.join(format!("{clean}.json")))
    }

    fn load_disk(&self) -> Option<Vec<RollbackRecord>> {
        let path = self.file()?;
        let text = fs::read_to_string(path).ok()?;
        let file: RollbackLogFile = serde_json::from_str(&text).ok()?;
        (file.schema == ROLLBACK_SCHEMA).then_some(file.records)
    }

    fn persist(&self) -> Result<()> {
        let Some(path) = self.file() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = RollbackLogFile {
            schema: ROLLBACK_SCHEMA.into(),
            workspace_id: self.workspace_id.clone(),
            records: self.records.clone(),
        };
        let text = serde_json::to_string_pretty(&file)?;
        let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), now_ms()));
        let result = (|| -> Result<()> {
            let mut handle = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            handle.write_all(text.as_bytes())?;
            handle.sync_all()?;
            fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn push(&mut self, mut record: RollbackRecord) {
        if record.id.is_empty() {
            record.id = super::now_ms().to_string();
        }
        if record.timestamp == 0 {
            record.timestamp = now_ms();
        }
        self.records.push(record);
        if self.records.len() > MAX_ROLLBACK_RECORDS {
            let excess = self.records.len() - MAX_ROLLBACK_RECORDS;
            self.records.drain(..excess);
        }
        let _ = self.persist();
    }

    pub fn records(&self) -> Vec<RollbackRecord> {
        self.records.clone()
    }

    pub fn last(&self) -> Option<RollbackRecord> {
        self.records.last().cloned()
    }
}

/// One open session summary used by format-level rollback.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RollbackSessionOutcome {
    pub doc_id: String,
    pub path: String,
    pub backend_before: WriteBackend,
    pub backend_after: WriteBackend,
    pub reopened: bool,
    pub refused_active: bool,
    pub pinned_draft: Option<String>,
    pub recovery_copy: Option<String>,
    pub message: String,
}

/// Result returned by session and format rollback APIs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RollbackOutcome {
    pub schema: String,
    pub ok: bool,
    pub action: RollbackAction,
    pub format: Option<String>,
    pub path: Option<String>,
    pub doc_id: Option<String>,
    pub message: String,
    #[serde(default)]
    pub sessions: Vec<RollbackSessionOutcome>,
    #[serde(default)]
    pub recovery_copy: Option<String>,
    #[serde(default)]
    pub pinned_draft: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<super::DocumentSnapshot>,
    #[serde(default)]
    pub record: Option<RollbackRecord>,
    /// Human hint shown by the UI after a rollback or refusal.
    #[serde(default)]
    pub recovery_hint: String,
}

impl RollbackOutcome {
    pub fn new(action: RollbackAction, message: impl Into<String>) -> Self {
        Self {
            schema: "harness-office-rollback/1".into(),
            ok: false,
            action,
            format: None,
            path: None,
            doc_id: None,
            message: message.into(),
            sessions: Vec::new(),
            recovery_copy: None,
            pinned_draft: None,
            snapshot: None,
            record: None,
            recovery_hint: String::new(),
        }
    }
}

/// Verify a published snapshot's bytes against its recorded SHA-256 digest and
/// optional quality report digest. Pure helper used by the artifacts archive.
pub fn verify_snapshot(
    bytes: &[u8],
    expected_digest: &str,
    report_bytes: Option<&[u8]>,
    expected_report_digest: Option<&str>,
) -> Result<(), String> {
    let digest = files::digest(bytes);
    if digest != expected_digest {
        return Err(format!(
            "发布快照摘要不匹配（期望 {expected_digest}，实际 {digest}）；快照可能已损坏"
        ));
    }
    if let (Some(report), Some(expected)) = (report_bytes, expected_report_digest) {
        let actual = files::digest(report);
        if actual != expected {
            return Err(format!(
                "质量报告摘要不匹配（期望 {expected}，实际 {actual}）；报告与快照绑定已失效"
            ));
        }
    }
    Ok(())
}

/// Format of a workspace path, if Office.
pub fn office_format_of(path: &str) -> Option<DocumentFormat> {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "pptx" => Some(DocumentFormat::Pptx),
        "xlsx" => Some(DocumentFormat::Xlsx),
        "docx" => Some(DocumentFormat::Docx),
        _ => None,
    }
}

/// Compatibility note for the upgrade/downgrade path: old P1 draft envelopes
/// (v1 legacy without `view`/`txn`; v2 with txn state) remain readable because
/// every added field is optional (`#[serde(default)]`).
pub fn compatibility_note() -> serde_json::Value {
    serde_json::json!({
        "schema": "harness-office-compat/1",
        "draft_envelopes": ["v1", "v2"],
        "oplog_records": 1,
        "txn_state": {
            "added_fields_optional": true,
            "backend": "rust|node (older logs without backend default to rust)",
            "pending": "default empty",
            "versions": "default empty",
            "rollback_aware": true,
        },
        "notes": [
            "旧日志（P1–P4 写入的草稿/操作日志/版本历史）在升级后仍按原字段读取；新增字段全部带默认值。",
            "降级到旧版编辑器时，Node 会话先固化草稿、验证可读，再关闭会话并以旧 Rust 写入后端重开。",
            "活跃会话（有未保存修改或待确认候选）中禁止切换写入器，只固化草稿并提示先保存或放弃。"
        ],
    })
}

/// Small helper for tests or callers that want a workspace file's digest.
pub fn file_digest(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    ensure!(bytes.len() <= 64 * 1024 * 1024, "file too large");
    Ok(files::digest(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_copy_path_is_sibling_and_unique() {
        let a = recovery_copy_path("docs/deck.pptx", 0, 0);
        let b = recovery_copy_path("docs/deck.pptx", 0, 1);
        assert!(a.starts_with("docs/deck.recovery-"));
        assert!(a.ends_with(".pptx"));
        assert_ne!(a, b);
        assert_eq!(recovery_copy_path("note.txt", 0, 0).split('.').count(), 3);
    }

    #[test]
    fn snapshot_verification_detects_mismatch() {
        let bytes = b"hello";
        let digest = files::digest(bytes);
        assert!(verify_snapshot(bytes, &digest, None, None).is_ok());
        assert!(verify_snapshot(b"changed", &digest, None, None).is_err());
        let report = b"{}";
        let report_digest = files::digest(report);
        assert!(verify_snapshot(bytes, &digest, Some(report), Some(&report_digest)).is_ok());
        assert!(verify_snapshot(bytes, &digest, Some(b"[]"), Some(&report_digest)).is_err());
    }
}
