//! Recoverable document drafts stored outside the workspace, one gzip-compressed
//! envelope per document: `~/.harness/document-drafts/<workspace_id>/<doc_id>.draft`.
//! Files are created 0600; a workspace keeps at most 64 drafts, each at most
//! 8 MiB compressed, and drafts older than 30 days are pruned.
use crate::documents::{DocOp, DocumentFormat, txn::TxnState};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_DRAFTS_PER_WORKSPACE: usize = 64;
pub const MAX_DRAFT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_DRAFT_UNCOMPRESSED: u64 = 64 * 1024 * 1024;
pub const DRAFT_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const VERSION: u32 = 2;
const LEGACY_VERSION: u32 = 1;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DraftInfo {
    pub doc_id: String,
    pub path: String,
    pub format: DocumentFormat,
    pub base_revision: String,
    pub view_revision: String,
    pub updated_at: u64,
    pub staged_ops: usize,
}

#[derive(Clone, Debug)]
pub struct Draft {
    pub doc_id: String,
    pub path: String,
    pub format: DocumentFormat,
    pub base_revision: String,
    pub view_revision: String,
    pub updated_at: u64,
    pub ops: Vec<DocOp>,
    pub base: Vec<u8>,
    /// Verified view bytes (candidate/commit result). Recovery restores these
    /// directly instead of re-running an external engine.
    pub view: Option<Vec<u8>>,
    /// Verified snapshots keyed by digest (version history / undo).
    pub snapshots: Vec<(String, Vec<u8>)>,
    /// Pending candidates, version history and backend lock.
    pub txn: TxnState,
}

impl Draft {
    pub fn info(&self) -> DraftInfo {
        DraftInfo {
            doc_id: self.doc_id.clone(),
            path: self.path.clone(),
            format: self.format,
            base_revision: self.base_revision.clone(),
            view_revision: self.view_revision.clone(),
            updated_at: self.updated_at,
            staged_ops: self.ops.len(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct DraftHeader {
    version: u32,
    doc_id: String,
    path: String,
    format: DocumentFormat,
    base_revision: String,
    view_revision: String,
    updated_at: u64,
    ops: Vec<DocOp>,
    base_len: u64,
    #[serde(default)]
    view_len: u64,
    #[serde(default)]
    has_view: bool,
    #[serde(default)]
    snapshots: Vec<(String, u64)>,
    #[serde(default)]
    txn: TxnState,
}

#[derive(Clone, Debug)]
pub struct DraftStore {
    root: PathBuf,
}

fn valid_doc_id(doc_id: &str) -> bool {
    !doc_id.is_empty()
        && doc_id.len() <= 64
        && doc_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl DraftStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure_root(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("无法创建草稿目录: {}", self.root.display()))?;
        let _ = fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700));
        Ok(())
    }

    fn file(&self, doc_id: &str) -> Result<PathBuf> {
        ensure!(valid_doc_id(doc_id), "无效的文档编号");
        Ok(self.root.join(format!("{doc_id}.draft")))
    }

    fn encode(draft: &Draft) -> Result<Vec<u8>> {
        let header = DraftHeader {
            version: VERSION,
            doc_id: draft.doc_id.clone(),
            path: draft.path.clone(),
            format: draft.format,
            base_revision: draft.base_revision.clone(),
            view_revision: draft.view_revision.clone(),
            updated_at: draft.updated_at,
            ops: draft.ops.clone(),
            base_len: draft.base.len() as u64,
            view_len: draft.view.as_ref().map(|v| v.len() as u64).unwrap_or(0),
            has_view: draft.view.is_some(),
            snapshots: draft
                .snapshots
                .iter()
                .map(|(digest, bytes)| (digest.clone(), bytes.len() as u64))
                .collect(),
            txn: draft.txn.clone(),
        };
        let header = serde_json::to_vec(&header)?;
        let mut raw = Vec::with_capacity(4 + header.len() + draft.base.len());
        raw.extend_from_slice(&(header.len() as u32).to_le_bytes());
        raw.extend_from_slice(&header);
        raw.extend_from_slice(&draft.base);
        if let Some(view) = &draft.view {
            raw.extend_from_slice(view);
        }
        for (_, bytes) in &draft.snapshots {
            raw.extend_from_slice(bytes);
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw)?;
        Ok(encoder.finish()?)
    }

    fn decode(bytes: &[u8]) -> Result<Draft> {
        let mut decoder = GzDecoder::new(bytes);
        let mut raw = Vec::new();
        decoder
            .by_ref()
            .take(MAX_DRAFT_UNCOMPRESSED + 1)
            .read_to_end(&mut raw)?;
        ensure!(raw.len() as u64 <= MAX_DRAFT_UNCOMPRESSED, "草稿解压后过大");
        ensure!(raw.len() >= 4, "草稿格式损坏");
        let header_len = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
        ensure!(4 + header_len <= raw.len(), "草稿格式损坏");
        let header: DraftHeader = serde_json::from_slice(&raw[4..4 + header_len])?;
        ensure!(
            header.version == VERSION || header.version == LEGACY_VERSION,
            "不支持的草稿版本"
        );
        let payload = &raw[4 + header_len..];
        ensure!(
            payload.len() as u64 >= header.base_len,
            "草稿基线长度不匹配"
        );
        let base = payload[..header.base_len as usize].to_vec();
        if header.version == LEGACY_VERSION {
            return Ok(Draft {
                doc_id: header.doc_id,
                path: header.path,
                format: header.format,
                base_revision: header.base_revision,
                view_revision: header.view_revision,
                updated_at: header.updated_at,
                ops: header.ops,
                base,
                view: None,
                snapshots: Vec::new(),
                txn: TxnState::default(),
            });
        }
        let mut cursor = header.base_len as usize;
        let view = if header.has_view {
            let end = cursor + header.view_len as usize;
            ensure!(end <= payload.len(), "草稿视图长度不匹配");
            let bytes = payload[cursor..end].to_vec();
            cursor = end;
            Some(bytes)
        } else {
            None
        };
        let mut snapshots = Vec::new();
        for (digest, len) in &header.snapshots {
            let end = cursor + *len as usize;
            ensure!(end <= payload.len(), "草稿快照长度不匹配");
            snapshots.push((digest.clone(), payload[cursor..end].to_vec()));
            cursor = end;
        }
        Ok(Draft {
            doc_id: header.doc_id,
            path: header.path,
            format: header.format,
            base_revision: header.base_revision,
            view_revision: header.view_revision,
            updated_at: header.updated_at,
            ops: header.ops,
            base,
            view,
            snapshots,
            txn: header.txn,
        })
    }

    pub fn save(&self, draft: &Draft) -> Result<()> {
        self.ensure_root()?;
        let file = self.file(&draft.doc_id)?;
        let encoded = Self::encode(draft)?;
        if encoded.len() > MAX_DRAFT_BYTES {
            bail!("草稿超过 8 MiB 上限");
        }
        let tmp = self.root.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_nanos()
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
        self.prune()?;
        Ok(())
    }

    fn read_header_and_check(&self, path: &Path, now: u64) -> Option<(DraftInfo, bool)> {
        let meta = fs::metadata(path).ok()?;
        if meta.len() > MAX_DRAFT_BYTES as u64 {
            return Some((
                DraftInfo {
                    doc_id: path.file_stem()?.to_str()?.to_owned(),
                    path: String::new(),
                    format: DocumentFormat::Text,
                    base_revision: String::new(),
                    view_revision: String::new(),
                    updated_at: 0,
                    staged_ops: 0,
                },
                false,
            ));
        }
        let mut bytes = Vec::new();
        OpenOptions::new()
            .read(true)
            .open(path)
            .ok()?
            .take(MAX_DRAFT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        let draft = Self::decode(&bytes).ok()?;
        let expired = draft.updated_at == 0 || draft.updated_at.saturating_add(DRAFT_TTL_MS) < now;
        Some((draft.info(), !expired))
    }

    pub fn prune(&self) -> Result<()> {
        if !self.root.exists() {
            return Ok(());
        }
        let now = now_ms();
        let mut entries: Vec<(DraftInfo, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.ends_with(".draft") {
                // Remove stale temp files older than an hour.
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
            match self.read_header_and_check(&path, now) {
                Some((info, true)) => entries.push((info, path)),
                _ => {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        entries.sort_by(|a, b| b.0.updated_at.cmp(&a.0.updated_at));
        for (_, path) in entries.into_iter().skip(MAX_DRAFTS_PER_WORKSPACE) {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    pub fn load(&self, doc_id: &str) -> Result<Option<Draft>> {
        let file = self.file(doc_id)?;
        let meta = match fs::metadata(&file) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if meta.len() > MAX_DRAFT_BYTES as u64 {
            bail!("草稿超过 8 MiB 上限");
        }
        let mut bytes = Vec::new();
        OpenOptions::new()
            .read(true)
            .open(&file)?
            .take(MAX_DRAFT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        let draft = Self::decode(&bytes)?;
        Ok(Some(draft))
    }

    pub fn list(&self) -> Result<Vec<DraftInfo>> {
        self.prune()?;
        let mut infos = Vec::new();
        if !self.root.exists() {
            return Ok(infos);
        }
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            if !name.to_str().is_some_and(|name| name.ends_with(".draft")) {
                continue;
            }
            if let Ok(Some(draft)) = self.load(
                entry
                    .path()
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(""),
            ) {
                infos.push(draft.info());
            }
        }
        infos.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(infos)
    }

    pub fn remove(&self, doc_id: &str) -> Result<()> {
        let file = self.file(doc_id)?;
        match fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn clear(&self) -> Result<()> {
        if self.root.exists() {
            fs::remove_dir_all(&self.root)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn draft(id: &str, updated_at: u64) -> Draft {
        Draft {
            doc_id: id.into(),
            path: format!("{id}.txt"),
            format: DocumentFormat::Text,
            base_revision: "base".into(),
            view_revision: "view".into(),
            updated_at,
            ops: vec![DocOp {
                op_id: "o1".into(),
                base_revision: "base".into(),
                actor: Default::default(),
                timestamp: 0,
                kind: crate::documents::DocOpKind::ReplaceText {
                    text: "hello".into(),
                },
            }],
            base: b"base bytes".to_vec(),
            view: Some(b"hello".to_vec()),
            snapshots: vec![("dig".into(), b"snap".to_vec())],
            txn: TxnState::default(),
        }
    }

    #[test]
    fn roundtrip_writes_0600_and_lists() {
        let dir = tempfile::tempdir().unwrap();
        let store = DraftStore::new(dir.path().join("drafts"));
        let now = now_ms();
        store.save(&draft("doc1", now)).unwrap();
        let file = store.root().join("doc1.draft");
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let loaded = store.load("doc1").unwrap().unwrap();
        assert_eq!(loaded.base, b"base bytes");
        assert_eq!(loaded.ops.len(), 1);
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].doc_id, "doc1");
        assert!(store.load("missing").unwrap().is_none());
        assert!(store.load("../evil").is_err());
        store.remove("doc1").unwrap();
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn prunes_expired_and_keeps_only_64_newest() {
        let dir = tempfile::tempdir().unwrap();
        let store = DraftStore::new(dir.path().join("drafts"));
        let now = now_ms();
        store.save(&draft("expired", 1)).unwrap();
        // save() prunes right away, so an expired draft is already gone.
        assert!(store.load("expired").unwrap().is_none());
        // Write files directly to exercise prune over capacity and TTL.
        store.ensure_root().unwrap();
        for i in 0..70u64 {
            let encoded = DraftStore::encode(&draft(&format!("d{i:02}"), now - i * 1000)).unwrap();
            fs::write(store.root().join(format!("d{i:02}.draft")), encoded).unwrap();
        }
        store.prune().unwrap();
        let list = store.list().unwrap();
        assert_eq!(list.len(), MAX_DRAFTS_PER_WORKSPACE);
        assert!(list.iter().any(|d| d.doc_id == "d00"));
        assert!(!list.iter().any(|d| d.doc_id == "d69"));
    }

    #[test]
    fn rejects_oversized_draft() {
        let dir = tempfile::tempdir().unwrap();
        let store = DraftStore::new(dir.path().join("drafts"));
        let mut big = draft("big", now_ms());
        big.base = vec![0u8; 9 * 1024 * 1024];
        // Incompressible-ish padding so gzip stays above 8 MiB.
        let mut x: u64 = 0x1234_5678_9abc_def0;
        for byte in big.base.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *byte = x as u8;
        }
        assert!(store.save(&big).is_err());
        assert!(!store.root().join("big.draft").exists());
    }
}
