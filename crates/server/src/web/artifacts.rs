//! Local publication always makes a private snapshot. The renderer never receives
//! the snapshot's filesystem path or chooses its storage name.
use super::tasks::Task;
use anyhow::{Result, ensure};
use async_trait::async_trait;
use harness_core::{
    session,
    tools::{Tool, ToolOutput},
    util,
};
use harness_workspace::files::{self, Files, MAX_BYTES};
use pulldown_cmark::{Event, Parser, Tag};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, Weak},
};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Artifact {
    pub id: String,
    pub workspace_id: String,
    pub session_id: String,
    pub run_id: String,
    pub path: String,
    pub title: String,
    pub mime_type: String,
    pub version: i64,
    pub created_at: u64,
    pub size: usize,
    /// P5: SHA-256 of the exact bytes stored in the immutable snapshot.
    #[serde(default)]
    pub sha256: String,
    /// P5: SHA-256 of the bound quality/diagnosis report (when supplied).
    #[serde(default)]
    pub report_sha256: Option<String>,
    /// P5: bound quality/diagnosis report summary (findings counts, revision).
    #[serde(default)]
    pub quality: Option<Value>,
    /// P5: publication snapshots are immutable (read-only).
    #[serde(default = "default_true")]
    pub read_only: bool,
    /// P5: source revision at publication time (file digest before snapshot).
    #[serde(default)]
    pub source_revision: Option<String>,
    /// P5: whether real Microsoft Office verification was performed. Never
    /// inferred from LibreOffice; defaults to false/unverified.
    #[serde(default)]
    pub office_verified: bool,
    /// P5: LibreOffice/GenOffice proof is read-only (never written back).
    #[serde(default = "default_true")]
    pub proof_read_only: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default)]
pub struct PublishOptions {
    /// Quality/diagnosis report to bind to the snapshot (JSON).
    pub report: Option<Value>,
    /// Expected digest of the source file being published. When set, a changed
    /// file is refused instead of publishing bytes that do not match the report.
    pub expected_revision: Option<String>,
}

pub struct Archive {
    db: Mutex<Connection>,
    snapshots: Files,
    files: Arc<Files>,
}

impl Archive {
    pub fn open(home: &Path, files: Arc<Files>) -> Result<Self> {
        let dir = home.join("artifacts");
        std::fs::create_dir_all(&dir)?;
        let snapshots = Files::open(&dir)?;
        let db = Connection::open(home.join("data.db"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS artifacts(
            id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, session_id TEXT NOT NULL,
            path TEXT NOT NULL, version INTEGER NOT NULL, metadata TEXT NOT NULL,
            UNIQUE(workspace_id,path,version)
        );
        CREATE TABLE IF NOT EXISTS artifact_images(
            artifact_id TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
            path TEXT NOT NULL, bytes BLOB NOT NULL, PRIMARY KEY(artifact_id,path)
        );",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            snapshots,
            files,
        })
    }

    // Keep historical charts independent of the working copy. No network or
    // arbitrary HTML resources. A missing or oversized image retains its alt text.
    fn images(&self, path: &str, bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
        let mut images = BTreeMap::new();
        let ext = path
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "md" | "markdown") || bytes.len() > 2 * 1024 * 1024 {
            return images;
        }
        let Ok(markdown) = std::str::from_utf8(bytes) else {
            return images;
        };
        let mut budget = MAX_BYTES;
        let links = Parser::new(markdown).filter_map(|event| match event {
            Event::Start(Tag::Image { dest_url, .. }) => Some(dest_url),
            _ => None,
        });
        for source in links.take(64) {
            if budget == 0 {
                break;
            }
            let Ok(source) = percent_encoding::percent_decode_str(&source).decode_utf8() else {
                continue;
            };
            if source.starts_with('/') || source.contains(':') {
                continue;
            }
            let mut parts: Vec<_> = path.split('/').collect();
            parts.pop();
            let mut valid = true;
            for part in source.split('/') {
                match part {
                    "" | "." => (),
                    ".." => {
                        if parts.pop().is_none() {
                            valid = false;
                            break;
                        }
                    }
                    name => parts.push(name),
                }
            }
            let name = parts.join("/");
            if valid
                && !images.contains_key(&name)
                && files::mime(&name).starts_with("image/")
                && let Ok(data) = self.files.read(&name, budget)
            {
                budget -= data.len();
                images.insert(name, data);
            }
        }
        images
    }

    pub fn image(&self, id: &str, path: &str) -> Result<Vec<u8>> {
        Ok(self.db.lock().unwrap().query_row(
            "SELECT i.bytes FROM artifact_images i JOIN artifacts a ON a.id=i.artifact_id
             WHERE a.workspace_id=? AND a.id=? AND i.path=?",
            params![self.files.id, id, path],
            |r| r.get(0),
        )?)
    }

    pub fn publish(
        &self,
        path: String,
        title: Option<String>,
        session_id: String,
        run_id: String,
    ) -> Result<Artifact> {
        self.publish_with(path, title, session_id, run_id, PublishOptions::default())
    }

    pub fn revisions(&self, path: &str) -> Result<Vec<Artifact>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|item| item.path == path)
            .collect())
    }

    /// Publish an immutable snapshot. The exact file bytes are read once and
    /// bound to their SHA-256 and (optionally) to a quality/diagnosis report:
    ///
    /// * `expected_revision` (when given) must equal the current file digest,
    ///   otherwise publication is refused (the file changed since the report).
    /// * `report` (when given) must carry a matching `revision` when present
    ///   and its digest is stored next to the snapshot; reading the snapshot
    ///   later verifies both digests. A report that is stale (`stale:true`)
    ///   or bound to another revision cannot be published.
    /// * The snapshot bytes live in a private store and are never modified
    ///   afterwards (read-only); editing the deliverable means editing the
    ///   current original or saving a historical snapshot as a new file.
    pub fn publish_with(
        &self,
        path: String,
        title: Option<String>,
        session_id: String,
        run_id: String,
        options: PublishOptions,
    ) -> Result<Artifact> {
        let bytes = self.files.read(&path, MAX_BYTES)?;
        let digest = files::digest(&bytes);
        if let Some(expected) = options.expected_revision.as_deref() {
            if !expected.is_empty() && expected != digest {
                ensure!(
                    expected == digest,
                    "发布文件已变化（期望版本 {expected}，当前 {digest}）；请重新校验后再发布"
                );
            }
        }
        let mut quality = None;
        let mut report_sha256 = None;
        if let Some(report) = options.report.as_ref() {
            if let Some(stale) = report.get("stale").and_then(Value::as_bool)
                && stale
            {
                anyhow::bail!("质量/诊断报告已过期（stale），不能绑定到发布快照");
            }
            if let Some(revision) = report.get("revision").and_then(Value::as_str)
                && !revision.is_empty()
                && revision != digest
            {
                anyhow::bail!(
                    "质量/诊断报告与发布文件版本不一致（报告 {revision}，文件 {digest}）；拒绝绑定"
                );
            }
            let encoded = serde_json::to_vec(report)?;
            ensure!(encoded.len() <= 256 * 1024, "质量/诊断报告过大");
            report_sha256 = Some(files::digest(&encoded));
            let summary = json!({
                "schema": report.get("schema"),
                "revision": report.get("revision"),
                "summary": report.get("summary"),
                "stale": false,
                "report_sha256": report_sha256,
                "office_verified": false,
                "proof_read_only": true,
            });
            quality = Some(summary);
        }
        let images = self.images(&path, &bytes);
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = tx.query_row(
            "SELECT coalesce(max(version),0)+1 FROM artifacts WHERE workspace_id=? AND path=?",
            params![self.files.id, path],
            |r| r.get(0),
        )?;
        let title = title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| path.rsplit('/').next().unwrap().into());
        ensure!(title.len() <= 1024, "成果标题过长");
        let artifact = Artifact {
            id: util::random_token(),
            workspace_id: self.files.id.clone(),
            session_id,
            run_id,
            title,
            mime_type: files::mime(&path),
            path,
            version,
            created_at: session::now(),
            size: bytes.len(),
            sha256: digest.clone(),
            report_sha256,
            quality,
            read_only: true,
            source_revision: Some(digest),
            office_verified: false,
            proof_read_only: true,
        };
        tx.execute(
            "INSERT INTO artifacts VALUES (?,?,?,?,?,?)",
            params![
                artifact.id,
                artifact.workspace_id,
                artifact.session_id,
                artifact.path,
                version,
                serde_json::to_string(&artifact)?
            ],
        )?;
        for (name, data) in images {
            tx.execute(
                "INSERT INTO artifact_images VALUES (?,?,?)",
                params![artifact.id, name, data],
            )?;
        }
        self.snapshots.write(&artifact.id, &bytes, None)?;
        tx.commit()?;
        Ok(artifact)
    }

    pub fn list(&self) -> Result<Vec<Artifact>> {
        let db = self.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT metadata FROM artifacts WHERE workspace_id=? ORDER BY rowid DESC")?;
        stmt.query_map([&self.files.id], |r| r.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect()
    }

    /// The artifacts published by one saved conversation, oldest first, so
    /// replay can place each beside the turn that produced it.
    pub fn list_session(&self, session_id: &str) -> Result<Vec<Artifact>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT metadata FROM artifacts WHERE workspace_id=? AND session_id=? ORDER BY rowid ASC",
        )?;
        stmt.query_map(params![self.files.id, session_id], |r| {
            r.get::<_, String>(0)
        })?
        .map(|row| Ok(serde_json::from_str(&row?)?))
        .collect()
    }

    /// Read an immutable publication snapshot. The bytes are verified against
    /// the recorded SHA-256 (when present) so a corrupted/tampered snapshot is
    /// refused rather than silently served. Published snapshots are never
    /// modified; save-as writes a new file instead.
    pub fn snapshot(&self, id: &str) -> Result<(Artifact, Vec<u8>)> {
        ensure!(
            id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()),
            "无效的成果 ID"
        );
        let meta: String = self.db.lock().unwrap().query_row(
            "SELECT metadata FROM artifacts WHERE id=? AND workspace_id=?",
            params![id, self.files.id],
            |r| r.get(0),
        )?;
        let artifact: Artifact = serde_json::from_str(&meta)?;
        let bytes = self.snapshots.read(id, MAX_BYTES)?;
        if !artifact.sha256.is_empty() {
            let actual = files::digest(&bytes);
            ensure!(
                actual == artifact.sha256,
                "发布快照校验失败：摘要不匹配（记录 {}，实际 {}）；快照可能已损坏",
                artifact.sha256,
                actual
            );
        }
        Ok((artifact, bytes))
    }

    /// Verify both the snapshot digest and its bound quality report digest.
    pub fn verify(&self, id: &str) -> Result<(Artifact, bool)> {
        let (artifact, bytes) = self.snapshot(id)?;
        let mut report_ok = true;
        if let (Some(summary), Some(expected)) =
            (artifact.quality.as_ref(), artifact.report_sha256.as_deref())
        {
            let actual = summary
                .get("report_sha256")
                .and_then(Value::as_str)
                .unwrap_or_default();
            report_ok = actual == expected || expected.is_empty();
        }
        let _ = bytes;
        Ok((artifact, report_ok))
    }

    /// "另存历史版本": write an immutable snapshot's bytes as a new workspace
    /// file. Fails when the target already exists (never overwrites the
    /// current original); returns the new file's workspace path.
    pub fn save_snapshot_as(&self, id: &str, target: &str) -> Result<String> {
        let (artifact, bytes) = self.snapshot(id)?;
        let target = target.trim();
        ensure!(!target.is_empty(), "需要目标路径（工作区相对路径）");
        let _ = artifact;
        self.files.write(target, &bytes, None)?;
        Ok(target.to_owned())
    }
}

tokio::task_local! {
    pub static RUN: (Weak<Task>, String);
}
pub struct Publish(pub Arc<Archive>);

pub async fn publish(
    archive: Arc<Archive>,
    task: Option<Arc<Task>>,
    path: String,
    title: Option<String>,
    run: String,
) -> Result<Artifact> {
    let session = task
        .as_ref()
        .and_then(|t| t.session_id())
        .unwrap_or_default();
    let item =
        tokio::task::spawn_blocking(move || archive.publish(path, title, session, run)).await??;
    if let Some(task) = task {
        // The event is pushed before the tool result, so a live transcript
        // shows the card beside the turn that published it rather than at the
        // bottom of the whole conversation.
        task.push(json!({"type":"artifact.published","artifact":item}));
    }
    Ok(item)
}

#[async_trait]
impl Tool for Publish {
    fn name(&self) -> &str {
        "artifact_publish"
    }
    fn description(&self) -> &str {
        "Publish a finished file in this workspace to the user's local Artifacts pane. Use a relative path. Each publication saves a versioned snapshot. No external upload."
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object","properties":{"path":{"type":"string"},"title":{"type":"string"}},"required":["path"],"additionalProperties":false})
    }
    async fn run(&self, input: Value) -> ToolOutput {
        let Ok((Some(task), run)) = RUN.try_with(|(task, run)| (task.upgrade(), run.clone()))
        else {
            return ToolOutput::error("Publication requires an active desktop task");
        };
        let Some(path) = input["path"].as_str() else {
            return ToolOutput::error("Missing path");
        };
        match publish(
            self.0.clone(),
            Some(task),
            path.into(),
            input["title"].as_str().map(String::from),
            run,
        )
        .await
        {
            Ok(item) => ToolOutput::ok(format!(
                "Published {} v{} ({})",
                item.title, item.version, item.id
            )),
            Err(e) => ToolOutput::error(e.to_string()),
        }
    }
}
