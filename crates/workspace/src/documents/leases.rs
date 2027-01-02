//! Cross-process owner lease files:
//! `~/.harness/document-leases/<workspace_id>/<doc_id>.json`.
//! A lease file is the shared source of truth when a lease root is configured;
//! writes are atomic (temp + fsync + rename) and 0600. Reads tolerate missing,
//! corrupt or expired files by ignoring them so editing never gets stuck.
use crate::documents::OwnerLease;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const VERSION: u32 = 1;
const MAX_LEASE_FILE_BYTES: u64 = 4096;

#[derive(Serialize, Deserialize)]
struct LeaseFile {
    version: u32,
    doc_id: String,
    client_id: String,
    expires_at: u64,
    /// Owning backend process id; lets a restarted process immediately ignore
    /// a lease left behind by a crashed/exited process (same-machine leases).
    #[serde(default)]
    pid: u32,
}

fn process_alive(pid: u32) -> bool {
    if pid == 0 || pid == std::process::id() {
        return true;
    }
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: kill(pid, 0) only performs an existence check.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[derive(Clone, Debug)]
pub struct LeaseStore {
    root: PathBuf,
}

fn valid_doc_id(doc_id: &str) -> bool {
    !doc_id.is_empty()
        && doc_id.len() <= 64
        && doc_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl LeaseStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure_root(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("无法创建租约目录: {}", self.root.display()))?;
        let _ = fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700));
        Ok(())
    }

    pub fn file(&self, doc_id: &str) -> Result<PathBuf> {
        if !valid_doc_id(doc_id) {
            anyhow::bail!("无效的文档编号");
        }
        Ok(self.root.join(format!("{doc_id}.json")))
    }

    /// Reads the raw (possibly expired) lease, tolerating corrupt files.
    pub fn read_raw(&self, doc_id: &str) -> Option<OwnerLease> {
        let path = self.file(doc_id).ok()?;
        let meta = fs::metadata(&path).ok()?;
        if meta.len() > MAX_LEASE_FILE_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        OpenOptions::new()
            .read(true)
            .open(&path)
            .ok()?
            .take(MAX_LEASE_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        let file: LeaseFile = serde_json::from_slice(&bytes).ok()?;
        if file.version != VERSION || file.doc_id != doc_id || file.client_id.trim().is_empty() {
            return None;
        }
        if !process_alive(file.pid) {
            return None;
        }
        Some(OwnerLease {
            client_id: file.client_id,
            expires_at: file.expires_at,
        })
    }

    /// Returns the active owner, automatically ignoring expired or corrupt leases.
    pub fn read(&self, doc_id: &str, now: u64) -> Option<OwnerLease> {
        self.read_raw(doc_id).filter(|lease| lease.expires_at > now)
    }

    pub fn write(&self, doc_id: &str, lease: &OwnerLease) -> Result<()> {
        self.ensure_root()?;
        let file = self.file(doc_id)?;
        let payload = LeaseFile {
            version: VERSION,
            doc_id: doc_id.to_owned(),
            client_id: lease.client_id.clone(),
            expires_at: lease.expires_at,
            pid: std::process::id(),
        };
        let encoded = serde_json::to_vec(&payload)?;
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
        Ok(())
    }

    pub fn remove(&self, doc_id: &str) -> Result<()> {
        let file = self.file(doc_id)?;
        match fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn writes_0600_reads_active_ignores_expired_and_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let store = LeaseStore::new(dir.path().join("leases"));
        let lease = OwnerLease {
            client_id: "a".into(),
            expires_at: 1_000,
        };
        store.write("doc1", &lease).unwrap();
        let file = store.file("doc1").unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(store.read("doc1", 999).unwrap().client_id, "a");
        assert!(store.read("doc1", 1_000).is_none());
        assert!(store.read("missing", 0).is_none());
        fs::write(&file, b"garbage").unwrap();
        assert!(store.read("doc1", 0).is_none());
        // A corrupt file can be overwritten by a new lease.
        store
            .write(
                "doc1",
                &OwnerLease {
                    client_id: "b".into(),
                    expires_at: 2_000,
                },
            )
            .unwrap();
        assert_eq!(store.read("doc1", 1_500).unwrap().client_id, "b");
        store.remove("doc1").unwrap();
        store.remove("doc1").unwrap();
        assert!(store.read("doc1", 0).is_none());
        assert!(store.file("../evil").is_err());
    }

    #[test]
    fn ignores_lease_left_by_a_dead_process() {
        let dir = tempfile::tempdir().unwrap();
        let store = LeaseStore::new(dir.path().join("leases"));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = child.id();
        child.wait().unwrap();
        store.ensure_root().unwrap();
        let file = store.file("doc1").unwrap();
        let json = format!(
            "{{\"version\":1,\"doc_id\":\"doc1\",\"client_id\":\"dead\",\"expires_at\":{},\"pid\":{dead_pid}}}",
            u64::MAX / 2
        );
        fs::write(&file, json).unwrap();
        assert!(store.read("doc1", 1_000).is_none());
        // A fresh owner can overwrite the stale file.
        store
            .write(
                "doc1",
                &OwnerLease {
                    client_id: "live".into(),
                    expires_at: u64::MAX / 2,
                },
            )
            .unwrap();
        assert_eq!(store.read("doc1", 1_000).unwrap().client_id, "live");
    }
}
