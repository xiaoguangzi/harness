use super::{
    artifacts::{self, Archive},
    *,
};
use axum::{
    Extension,
    body::Bytes,
    extract::{
        DefaultBodyLimit,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
};
use harness_workspace::{
    documents::{
        ConflictInfo, DocError, DocOp, DocumentId, DocumentNotice, DocumentStore, LeaseAction,
        NodeEngine, NodeEngineRequest, NodeOpOutcome, ResolveAction, TxnRequest, WriteBackend,
        txn::{AffectedObject, EngineStatus, NodeEngineFuture},
    },
    files::{self, Files, MAX_BYTES},
    scheduling,
    terminal::Terminal,
    watch::{Change, Watch},
};
use std::{collections::HashMap, io::Write, path::Path as FsPath, time::Duration};
use tokio::sync::broadcast;

pub struct Workspace {
    pub files: Arc<Files>,
    pub documents: Arc<DocumentStore>,
    pub archive: Arc<Archive>,
    pub browser: Arc<browser::Bridge>,
    watch: Watch,
    pdf_cache: Mutex<HashMap<String, Vec<u8>>>,
    managed: bool,
}
type Ws = Arc<Workspace>;

impl Workspace {
    pub fn open(home: &FsPath) -> Result<Ws> {
        let files = Arc::new(Files::open(&std::env::current_dir()?)?);
        let archive = Arc::new(Archive::open(home, files.clone())?);
        let watch = Watch::start(files.clone())?;
        let drafts_root = home.join("document-drafts").join(&files.id);
        let oplog_root = home.join("document-ops").join(&files.id);
        let leases_root = home.join("document-leases").join(&files.id);
        let rollback_root = home.join("document-rollbacks").join(&files.id);
        let switches = harness_workspace::documents::OfficeSwitches::new(
            harness_workspace::documents::rollout::default_config_path_for(home),
        );
        let events_tx = watch.events.clone();
        let notifier = Arc::new(move |notice: DocumentNotice| {
            let _ = events_tx.send(Change::document(&notice));
        });
        let documents = Arc::new(
            DocumentStore::new(files.clone())
                .with_drafts(drafts_root)
                .with_oplog(oplog_root)
                .with_leases(leases_root)
                .with_rollbacks(rollback_root)
                .with_switches(switches)
                .with_notifier(notifier)
                .with_engine(Arc::new(RestrictedNodeEngine)),
        );
        // After the watcher's stability window, reconcile open sessions with
        // disk changes. Self-saves already match disk_revision and are ignored.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let mut rx = watch.events.subscribe();
            let docs = documents.clone();
            runtime.spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(change)
                            if change.doc_id.is_none()
                                && matches!(
                                    change.kind,
                                    "file_changed" | "file_created" | "file_deleted"
                                ) =>
                        {
                            let docs = docs.clone();
                            let path = change.path.clone();
                            let _ =
                                tokio::task::spawn_blocking(move || docs.check_path(&path)).await;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }
        let managed = home
            .join("workspaces")
            .canonicalize()
            .is_ok_and(|base| files.path.parent() == Some(&base));
        Ok(Arc::new(Self {
            files,
            documents,
            archive,
            browser: Arc::default(),
            watch,
            managed,
            pdf_cache: Mutex::default(),
        }))
    }
}

// Mount only the current server's workspace id. No request can supply a new root.
pub fn routes(workspace: Option<&Ws>) -> Router<Shared> {
    let Some(ws) = workspace else {
        return Router::new();
    };
    let api = Router::new()
        .route("/files", get(list))
        .route("/files/stat", get(stat))
        .route("/files/content", get(content).put(save))
        .route(
            "/files/office-edit",
            get(office_edit_get).put(office_edit_put),
        )
        .route(
            "/files/docx-edit",
            get(office_edit_get).put(office_edit_put),
        )
        .route("/files/download", get(download))
        .route("/files/move", post(move_file))
        .route("/documents", get(documents_open))
        .route("/documents/drafts", get(document_drafts))
        .route("/documents/inspect", get(document_inspect))
        .route("/documents/diagnose", get(document_diagnose))
        .route("/documents/xlsx-view", get(document_xlsx_view))
        .route("/documents/docx-view", get(document_docx_view))
        .route("/documents/{doc}/inspect", post(document_inspect_doc))
        .route("/documents/{doc}/txn", post(document_txn))
        .route("/documents/{doc}/prepare", post(document_prepare))
        .route("/documents/{doc}/commit", post(document_commit))
        .route("/documents/{doc}/reject", post(document_reject))
        .route("/documents/{doc}/undo", post(document_undo))
        .route("/documents/{doc}/undo-last", post(document_undo_last))
        .route("/documents/{doc}/backend", post(document_backend))
        .route("/documents/{doc}/rollback", post(document_rollback))
        .route(
            "/documents/switches",
            get(document_switches).post(document_set_switch),
        )
        .route("/documents/rollback", post(document_rollback_format))
        .route("/documents/status", get(document_office_status))
        .route("/artifacts/{id}/verify", get(artifact_verify))
        .route("/artifacts/{id}/save-as", post(artifact_save_as))
        .route("/artifacts/revisions", get(artifact_revisions))
        .route("/documents/{doc}/ops", post(document_ops))
        .route("/documents/{doc}/save", post(document_save))
        .route("/documents/{doc}/reload", post(document_reload))
        .route("/documents/{doc}/resolve", post(document_resolve))
        .route("/documents/{doc}/discard", post(document_discard))
        .route("/documents/{doc}/close", post(document_close))
        .route("/documents/{doc}/restore", post(document_restore))
        .route("/documents/{doc}/lease", post(document_lease))
        .route("/files/search", post(search))
        .route("/files/upload", post(upload))
        .route("/files/diff", get(diff))
        .route("/changes", get(changes))
        .route("/project-changes", get(project_changes))
        .route("/events", get(events))
        .route("/artifacts", get(list_artifacts).post(publish))
        .route("/browser", get(browser_rpc))
        .route("/terminal", get(terminal))
        .layer(DefaultBodyLimit::max(MAX_BYTES))
        .layer(Extension(ws.clone()));
    Router::new().nest(&format!("/api/workspaces/{}", ws.files.id), api)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(|e| bad_request(e.to_string()))
}

fn doc_api_error(error: DocError) -> (StatusCode, Json<Value>) {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(error.body()))
}

async fn blocking_doc<T: Send + 'static>(
    work: impl FnOnce() -> std::result::Result<T, DocError> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(doc_api_error)
}

fn file_access_for(ws: &Workspace, path: &str) -> scheduling::Access {
    let absolute = ws.files.path.join(path).to_string_lossy().into_owned();
    scheduling::file_access(&json!({"path": absolute}))
}

fn legacy_conflict(
    ws: &Workspace,
    path: &str,
    base_revision: &str,
    disk_revision: String,
) -> DocError {
    DocError::Conflict(ConflictInfo {
        doc_id: DocumentId::derive(&ws.files.id, path)
            .map(|id| id.0)
            .unwrap_or_default(),
        path: path.to_owned(),
        base_revision: base_revision.to_owned(),
        disk_revision,
    })
}
#[derive(Deserialize, Default)]
struct FileQuery {
    #[serde(default)]
    path: String,
    artifact: Option<String>,
    image: Option<String>,
    revision: Option<String>,
    mode: Option<String>,
    task: Option<u64>,
    turn: Option<String>,
}

async fn list(
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
) -> ApiResult<Json<Vec<files::Entry>>> {
    blocking(move || ws.files.list(&q.path)).await.map(Json)
}
async fn stat(
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
) -> ApiResult<Json<files::Entry>> {
    blocking(move || ws.files.stat(&q.path)).await.map(Json)
}

fn read(ws: &Workspace, q: FileQuery) -> Result<(String, Vec<u8>)> {
    if let Some(id) = q.artifact {
        if let Some(path) = q.image {
            let data = ws.archive.image(&id, &path)?;
            return Ok((path, data));
        }
        let (meta, bytes) = ws.archive.snapshot(&id)?;
        return Ok((meta.path, bytes));
    }
    // P5 read switch: a format whose read capability is disabled must not be
    // served (read-only preview for other formats still works). Published
    // immutable snapshots above are independent of the working file.
    if let Some(format) = harness_workspace::documents::p5::office_format_of(&q.path) {
        if let Some(reason) = ws.documents.switches().read_block_reason(format) {
            anyhow::bail!("{}（只读查看亦已停用）", reason.message);
        }
    }
    let bytes = ws.files.read(&q.path, MAX_BYTES)?;
    Ok((q.path, bytes))
}

fn render_office_pdf(ws: &Workspace, digest: &str, ext: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    if let Some(cached) = ws.pdf_cache.lock().unwrap().get(digest).cloned() {
        return Ok(cached);
    }
    let mut file = tempfile::Builder::new()
        .suffix(&format!(".{ext}"))
        .tempfile()?;
    file.write_all(bytes)?;
    let pdf = crate::tools::office::render_to_pdf(file.path()).map_err(anyhow::Error::msg)?;
    let mut cache = ws.pdf_cache.lock().unwrap();
    if cache.len() >= 24 {
        cache.clear();
    }
    cache.insert(digest.to_string(), pdf.clone());
    Ok(pdf)
}

fn extract_office_text(ext: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    let mut file = tempfile::Builder::new()
        .suffix(&format!(".{ext}"))
        .tempfile()?;
    file.write_all(bytes)?;
    let text = crate::tools::office::extract(file.path()).map_err(anyhow::Error::msg)?;
    Ok(text.into_bytes())
}

async fn content(Extension(ws): Extension<Ws>, Query(q): Query<FileQuery>) -> ApiResult<Response> {
    // P5 preview switch: PDF proof and slide canvas preview are gated per format.
    if matches!(q.mode.as_deref(), Some("pdf") | Some("slides"))
        && q.artifact.is_none()
        && let Some(format) = harness_workspace::documents::p5::office_format_of(&q.path)
        && !ws.documents.switches().preview_allowed(format)
    {
        let switch = ws.documents.switches().state(
            format,
            harness_workspace::documents::OfficeCapability::Preview,
        );
        return Err(bad_request(format!(
            "{} 预览已被开关停用（{}）",
            switch.format, switch.reason
        )));
    }
    if q.mode.as_deref() == Some("slides") {
        let (path, bytes) = blocking(move || {
            if q.artifact.is_none()
                && let Some(revision) = q.revision.as_deref()
            {
                let bytes = ws
                    .documents
                    .presentation_view(&q.path, revision)
                    .map_err(|e| anyhow::anyhow!(e.message()))?;
                Ok((q.path, bytes))
            } else {
                read(&ws, q)
            }
        })
        .await?;
        if !path.to_ascii_lowercase().ends_with(".pptx") {
            return Err(bad_request("仅支持 PPTX"));
        }
        let revision = files::digest(&bytes);
        let data = crate::tools::office_author::runtime::preview_slides(bytes)
            .await
            .map_err(|e| bad_request(e.to_string()))?;
        return Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            [
                ("x-revision", revision),
                ("x-office-mode", "slides".to_string()),
            ],
            data,
        )
            .into_response());
    }
    if q.mode.as_deref() == Some("raw") {
        let (path, bytes) = blocking(move || {
            if q.artifact.is_none() {
                if let Some(revision) = q.revision.as_deref() {
                    if let Some(view) = ws.documents.session_bytes_for_revision(&q.path, revision) {
                        return Ok((q.path.clone(), view));
                    }
                }
            }
            read(&ws, q)
        })
        .await?;
        let mime = files::mime(&path);
        let revision = files::digest(&bytes);
        return Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            [
                ("x-file-type", mime),
                ("x-revision", revision),
                ("x-office-mode", "raw".to_string()),
            ],
            bytes,
        )
            .into_response());
    }
    blocking(move || {
        let requested_mode = q.mode.clone();
        let mut source_q = FileQuery {
            path: q.path.clone(),
            artifact: q.artifact.clone(),
            image: q.image.clone(),
            revision: q.revision.clone(),
            mode: q.mode.clone(),
            task: q.task,
            turn: q.turn.clone(),
        };
        let session_bytes = if q.artifact.is_none() {
            q.revision
                .as_deref()
                .and_then(|rev| ws.documents.session_bytes_for_revision(&q.path, rev))
        } else {
            None
        };
        let (path, bytes) = if let Some(view) = session_bytes {
            source_q.mode = None;
            (q.path.clone(), view)
        } else {
            read(&ws, source_q)?
        };
        let ext = path.rsplit('.').next().unwrap_or_default().to_lowercase();
        let source_digest = files::digest(&bytes);
        let office_kind = crate::tools::office::kind_for(FsPath::new(&path));
        let (data, mime, office_mode, revision) = match office_kind {
            Some(crate::tools::office::Kind::Docx | crate::tools::office::Kind::Pptx) => {
                if requested_mode.as_deref() == Some("text") {
                    let text = extract_office_text(&ext, &bytes)?;
                    (
                        text,
                        "application/x-harness-office".to_string(),
                        "text".to_string(),
                        source_digest,
                    )
                } else {
                    match render_office_pdf(&ws, &source_digest, &ext, &bytes) {
                        Ok(pdf) => (
                            pdf,
                            "application/pdf".to_string(),
                            "pdf".to_string(),
                            source_digest,
                        ),
                        Err(err) => {
                            if requested_mode.as_deref() == Some("pdf") {
                                return Err(err);
                            }
                            let text = extract_office_text(&ext, &bytes)?;
                            (
                                text,
                                "application/x-harness-office".to_string(),
                                "text".to_string(),
                                source_digest,
                            )
                        }
                    }
                }
            }
            Some(crate::tools::office::Kind::Xlsx) => {
                if requested_mode.as_deref() == Some("pdf") {
                    let pdf = render_office_pdf(&ws, &source_digest, &ext, &bytes)?;
                    (
                        pdf,
                        "application/pdf".to_string(),
                        "pdf".to_string(),
                        source_digest,
                    )
                } else {
                    let text = extract_office_text(&ext, &bytes)?;
                    (
                        text,
                        "application/x-harness-office".to_string(),
                        "table".to_string(),
                        source_digest,
                    )
                }
            }
            None => {
                let revision = source_digest;
                (bytes, files::mime(&path), String::new(), revision)
            }
        };
        Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            [
                ("x-revision", revision),
                ("x-file-type", mime),
                ("x-office-mode", office_mode),
            ],
            data,
        )
            .into_response())
    })
    .await
}
async fn download(Extension(ws): Extension<Ws>, Query(q): Query<FileQuery>) -> ApiResult<Response> {
    blocking(move || {
        let (_, bytes) = read(&ws, q)?;
        Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CONTENT_DISPOSITION, "attachment"),
            ],
            bytes,
        )
            .into_response())
    })
    .await
}

async fn save(
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
    bytes: Bytes,
) -> ApiResult<Json<Value>> {
    let revision = q
        .revision
        .ok_or_else(|| bad_request("保存需要原文件版本"))?;
    files::validate(&q.path).map_err(bad_request)?;
    // Lock order: scheduler file guard first, then the per-document session
    // mutex inside spawn_blocking. Never acquire the scheduler while holding a
    // document session lock (DocumentStore never calls the scheduler).
    let access = file_access_for(&ws, &q.path);
    let _guard = scheduling::acquire(access).await.map_err(bad_request)?;
    let path = q.path.clone();
    blocking_doc(move || {
        let prior = ws
            .files
            .read(&path, 2 * 1024 * 1024)
            .map_err(|e| DocError::InvalidInput(e.to_string()))?;
        match ws.files.write(&path, &bytes, Some(&revision)) {
            Ok(()) => {}
            Err(error) if error.downcast_ref::<files::RevisionConflict>().is_some() => {
                let disk = ws
                    .files
                    .read(&path, MAX_BYTES)
                    .map(|b| files::digest(&b))
                    .unwrap_or_default();
                return Err(legacy_conflict(&ws, &path, &revision, disk));
            }
            Err(error) => return Err(DocError::InvalidInput(error.to_string())),
        }
        ws.documents.record_editor_change(&path, Some(prior));
        Ok(Json(json!({"revision":files::digest(&bytes)})))
    })
    .await
}

#[path = "office_edit.rs"]
mod office_edit;
#[derive(serde::Serialize)]
struct OfficeView {
    revision: String,
    blocks: Vec<office_edit::Block>,
}
#[derive(Deserialize)]
struct OfficePut {
    revision: String,
    edits: Vec<office_edit::Edit>,
}

async fn office_edit_get(
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
) -> ApiResult<Json<OfficeView>> {
    blocking(move || {
        files::validate(&q.path)?;
        let bytes = ws.files.read(&q.path, MAX_BYTES)?;
        let (_, blocks) = office_edit::process(&bytes, &q.path, &[])?;
        Ok(Json(OfficeView {
            revision: files::digest(&bytes),
            blocks,
        }))
    })
    .await
}
async fn office_edit_put(
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
    Json(req): Json<OfficePut>,
) -> ApiResult<Json<Value>> {
    if req.edits.is_empty() || q.artifact.is_some() {
        return Err(bad_request("需要编辑工作区文件"));
    }
    files::validate(&q.path).map_err(bad_request)?;
    let access = file_access_for(&ws, &q.path);
    let _guard = scheduling::acquire(access).await.map_err(bad_request)?;
    let path = q.path.clone();
    blocking_doc(move || {
        let prior = ws
            .files
            .read(&path, MAX_BYTES)
            .map_err(|e| DocError::InvalidInput(e.to_string()))?;
        let actual = files::digest(&prior);
        if actual != req.revision {
            return Err(legacy_conflict(&ws, &path, &req.revision, actual));
        }
        let (bytes, _) = office_edit::process(&prior, &path, &req.edits)
            .map_err(|e| DocError::InvalidInput(e.to_string()))?;
        match ws.files.write(&path, &bytes, Some(&req.revision)) {
            Ok(()) => {}
            Err(error) if error.downcast_ref::<files::RevisionConflict>().is_some() => {
                let disk = ws
                    .files
                    .read(&path, MAX_BYTES)
                    .map(|b| files::digest(&b))
                    .unwrap_or_default();
                return Err(legacy_conflict(&ws, &path, &req.revision, disk));
            }
            Err(error) => return Err(DocError::InvalidInput(error.to_string())),
        }
        ws.documents.record_editor_change(&path, Some(prior));
        Ok(Json(json!({"revision":files::digest(&bytes)})))
    })
    .await
}

async fn upload(
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
    bytes: Bytes,
) -> ApiResult<Json<Value>> {
    let _guard = scheduling::acquire(scheduling::Access::Workspace)
        .await
        .map_err(bad_request)?;
    blocking(move || {
        let path = ws
            .files
            .upload(if ws.managed { "inputs" } else { "" }, &q.path, &bytes)?;
        Ok(Json(json!({"path":path})))
    })
    .await
}
#[derive(Deserialize)]
struct Move {
    from: String,
    to: String,
}
async fn move_file(Extension(ws): Extension<Ws>, Json(req): Json<Move>) -> ApiResult<Json<Value>> {
    let _guard = scheduling::acquire(scheduling::Access::Workspace)
        .await
        .map_err(bad_request)?;
    blocking_doc(move || {
        ws.documents.ensure_move_allowed(&req.from, &req.to)?;
        ws.files
            .move_file(&req.from, &req.to)
            .map_err(|e| DocError::InvalidInput(e.to_string()))?;
        ws.documents.on_moved(&req.from, &req.to);
        Ok(Json(json!({"path":req.to})))
    })
    .await
}
#[derive(Deserialize)]
struct Search {
    query: String,
}
async fn search(
    Extension(ws): Extension<Ws>,
    Json(req): Json<Search>,
) -> ApiResult<Json<Vec<Value>>> {
    blocking(move || ws.files.search(&req.query))
        .await
        .map(Json)
}

#[derive(Deserialize, Default)]
struct DocumentQuery {
    #[serde(default)]
    path: Option<String>,
    client_id: Option<String>,
}

async fn documents_open(
    Extension(ws): Extension<Ws>,
    Query(q): Query<DocumentQuery>,
) -> ApiResult<Json<Value>> {
    let DocumentQuery { path, client_id } = q;
    match path.filter(|path| !path.is_empty()) {
        Some(path) => blocking_doc(move || ws.documents.open(&path, client_id.as_deref()))
            .await
            .map(|snapshot| Json(json!(snapshot))),
        None => Ok(Json(json!(ws.documents.list(client_id.as_deref())))),
    }
}

#[derive(Deserialize, Default)]
struct DocumentOpsRequest {
    #[serde(default)]
    ops: Vec<DocOp>,
    #[serde(default)]
    client_id: Option<String>,
}

async fn document_ops(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentOpsRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || ws.documents.apply(&doc, req.ops, req.client_id.as_deref()))
        .await
        .map(|snapshot| Json(json!(snapshot)))
}

#[derive(Deserialize, Default)]
struct DocumentSaveRequest {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    revision: Option<String>,
}

async fn document_save(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentSaveRequest>,
) -> ApiResult<Json<Value>> {
    let path = ws.documents.path_of(&doc).map_err(doc_api_error)?;
    // Lock order matches legacy save: scheduler file guard, then per-doc lock.
    let access = file_access_for(&ws, &path);
    let _guard = scheduling::acquire(access).await.map_err(bad_request)?;
    blocking_doc(move || {
        ws.documents
            .save(&doc, req.client_id.as_deref(), req.revision.as_deref())
    })
    .await
    .map(|snapshot| Json(json!(snapshot)))
}

#[derive(Deserialize, Default)]
struct DocumentClientRequest {
    #[serde(default)]
    client_id: Option<String>,
}

async fn document_reload(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentClientRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || ws.documents.reload(&doc, req.client_id.as_deref()))
        .await
        .map(|snapshot| Json(json!(snapshot)))
}

async fn document_discard(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentClientRequest>,
) -> ApiResult<Json<Value>> {
    let discard_doc = doc.clone();
    let ws_first = ws.clone();
    match blocking_doc(move || {
        ws_first
            .documents
            .discard(&discard_doc, req.client_id.as_deref())
    })
    .await
    {
        Ok(snapshot) => Ok(Json(json!(snapshot))),
        Err((StatusCode::NOT_FOUND, _)) => {
            let remove_doc = doc.clone();
            let removed =
                tokio::task::spawn_blocking(move || ws.documents.remove_draft(&remove_doc))
                    .await
                    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
                    .map_err(doc_api_error)?;
            if removed {
                Ok(Json(json!({"doc_id": doc, "discarded": true})))
            } else {
                Err(doc_api_error(DocError::NotFound(format!(
                    "文档会话不存在: {doc}"
                ))))
            }
        }
        Err(error) => Err(error),
    }
}

async fn document_close(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || ws.documents.close(&doc))
        .await
        .map(|snapshot| Json(json!(snapshot)))
}

async fn document_drafts(Extension(ws): Extension<Ws>) -> ApiResult<Json<Value>> {
    let drafts = tokio::task::spawn_blocking(move || ws.documents.drafts())
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!(drafts)))
}

#[derive(Deserialize, Default)]
struct DocumentRestoreRequest {
    #[serde(default)]
    client_id: Option<String>,
}

async fn document_restore(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentRestoreRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || ws.documents.restore_draft(&doc, req.client_id.as_deref()))
        .await
        .map(|snapshot| Json(json!(snapshot)))
}

#[derive(Deserialize)]
struct DocumentLeaseRequest {
    client_id: String,
    #[serde(default)]
    action: Option<String>,
}

async fn document_lease(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentLeaseRequest>,
) -> ApiResult<Json<Value>> {
    if req.client_id.trim().is_empty() {
        return Err(doc_api_error(DocError::InvalidInput(
            "client_id 不能为空".into(),
        )));
    }
    let action = match req.action.as_deref().unwrap_or("acquire") {
        "acquire" => LeaseAction::Acquire,
        "renew" | "heartbeat" => LeaseAction::Renew,
        "release" => LeaseAction::Release,
        "takeover" => LeaseAction::Takeover,
        other => {
            return Err(doc_api_error(DocError::InvalidInput(format!(
                "未知的租约操作: {other}"
            ))));
        }
    };
    blocking_doc(move || ws.documents.lease(&doc, &req.client_id, action))
        .await
        .map(|snapshot| Json(json!(snapshot)))
}

#[derive(Deserialize)]
struct DocumentResolveRequest {
    action: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
}

async fn document_resolve(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentResolveRequest>,
) -> ApiResult<Json<Value>> {
    let action = match req.action.as_str() {
        "reload" => ResolveAction::Reload,
        "overwrite" => ResolveAction::Overwrite,
        "save_as" => ResolveAction::SaveAs(req.path.clone().ok_or_else(|| {
            doc_api_error(DocError::InvalidInput("save_as 需要提供 path".into()))
        })?),
        other => {
            return Err(doc_api_error(DocError::InvalidInput(format!(
                "未知的冲突处理方式: {other}"
            ))));
        }
    };
    let path = ws.documents.path_of(&doc).map_err(doc_api_error)?;
    let access = file_access_for(&ws, &path);
    let _guard = scheduling::acquire(access).await.map_err(bad_request)?;
    blocking_doc(move || ws.documents.resolve(&doc, action, req.client_id.as_deref()))
        .await
        .map(|snapshot| Json(json!(snapshot)))
}

/// Restricted Node/GenOffice write engine (PPT allow-listed actions). The
/// runtime receives bytes and a validated action JSON through stdin only; no
/// paths, scripts or network access ever leave Rust.
struct RestrictedNodeEngine;

impl NodeEngine for RestrictedNodeEngine {
    fn status(&self) -> EngineStatus {
        match harness_core::tools::office_author::runtime::resolve_node() {
            Ok(_) => EngineStatus {
                available: true,
                reason: None,
            },
            Err(error) => EngineStatus {
                available: false,
                reason: Some(format!("运行时缺失：{error}")),
            },
        }
    }

    fn apply<'a>(&'a self, request: NodeEngineRequest) -> NodeEngineFuture<'a> {
        Box::pin(async move {
            // `txn.rs` already converted the op into the allow-listed action
            // JSON (1-based slide part number, durable/creationId/shapeId).
            if !request.action.is_object() {
                return Err(DocError::InputRejected(
                    "受限 Node 引擎请求缺少结构化 action".into(),
                ));
            }
            // DOCX: docx-engine (docx.cjs). The op name decides which engine
            // runs; the session format/backend never switches per request.
            if request.op == "replace_text_range"
                || request.op == "format_text_range"
                || request.op == "replace_paragraph_runs"
                || request.op == "merge_paragraphs"
                || request.op == "set_image_size"
                || request.op == "split_paragraph"
                || request.op == "set_table_cell"
                || request.op == "replace_table_cell_runs"
                || request.op == "table_edit"
                || request.op == "replace_paragraph_list"
                || request.op == "set_paragraph_style"
                || request.op == "set_run_format"
                || request.op == "insert_paragraph"
                || request.op == "delete_paragraph"
            {
                if request.action.get("action").and_then(|v| v.as_str()) == Some("applyCells") {
                    return Err(DocError::InputRejected("动作与会话格式不匹配".into()));
                }
                let outcome = harness_core::tools::office_author::runtime::apply_docx_txn(
                    request.bytes,
                    &request.action,
                )
                .await
                .map_err(|error| DocError::Unsupported(format!("受限 docx 引擎失败: {error}")))?;
                return Ok(NodeOpOutcome {
                    bytes: outcome.bytes,
                    affected: Vec::new(),
                    warnings: Vec::new(),
                    meta: outcome.meta,
                });
            }
            // XLSX: xlsx-gateway engine (xlsx.cjs). The session format decides
            // which engine runs; clients never choose a backend per request.
            if request.action.get("action").and_then(|v| v.as_str()) == Some("applyCells") {
                let outcome = harness_core::tools::office_author::runtime::apply_xlsx_txn(
                    request.bytes,
                    &request.action,
                )
                .await
                .map_err(|error| DocError::Unsupported(format!("受限 xlsx 引擎失败: {error}")))?;
                return Ok(NodeOpOutcome {
                    bytes: outcome.bytes,
                    affected: Vec::new(),
                    warnings: Vec::new(),
                    meta: outcome.meta,
                });
            }
            let slide = request.selection.slide.ok_or_else(|| {
                DocError::InputRejected("选区缺少 slide，无法调用受限 Node 引擎".into())
            })?;
            let outcome = harness_core::tools::office_author::runtime::apply_slides_txn(
                request.bytes,
                &request.action,
            )
            .await
            .map_err(|error| DocError::Unsupported(format!("受限 Node 引擎失败: {error}")))?;
            let before = outcome
                .meta
                .get("before")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            let after = outcome
                .meta
                .get("after")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            let affected = vec![AffectedObject {
                slide: Some(slide),
                shape: request.selection.shape.clone(),
                shape_id: request.selection.shape_id,
                changed: before != after,
                before,
                after,
                creation_id: request.selection.creation_id.clone(),
                ..AffectedObject::default()
            }];
            let warnings = outcome
                .meta
                .get("warnings")
                .and_then(|value| value.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Ok(NodeOpOutcome {
                bytes: outcome.bytes,
                affected,
                warnings,
                meta: serde_json::Value::Null,
            })
        })
    }
}

/// Version-bound PPTX diagnosis: reads the session view (or the disk file when
/// no session is open), asks the restricted Node engine for findings and
/// returns the report tagged with the revision it was computed for. A request
/// whose `revision` no longer matches returns `stale:true` and empty findings,
/// so an old report can never overwrite a newer revision.
#[derive(Deserialize, Default)]
struct DocumentDiagnoseQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    doc: Option<String>,
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    fonts: Option<String>,
}

async fn document_diagnose(
    Extension(ws): Extension<Ws>,
    Query(q): Query<DocumentDiagnoseQuery>,
) -> ApiResult<Json<Value>> {
    let path = if let Some(path) = q.path.clone() {
        path
    } else if let Some(doc) = q.doc.as_deref() {
        ws.documents.path_of(doc).map_err(doc_api_error)?
    } else {
        return Err(bad_request("需要 path 或 doc 参数"));
    };
    if !path.to_ascii_lowercase().ends_with(".pptx") {
        return Err(bad_request("仅支持 PPTX 诊断"));
    }
    let revision = q.revision.clone().unwrap_or_default();
    let view = blocking_doc(move || {
        ws.documents
            .diagnostic_view(q.doc.as_deref(), &path, &revision)
    })
    .await?;
    let fonts: Option<Vec<String>> = q.fonts.as_deref().map(|value| {
        value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect()
    });
    let requested = view.requested_revision.clone().unwrap_or_default();
    let mut options = serde_json::json!({
        "revision": if requested.is_empty() { view.revision.clone() } else { requested.clone() },
        "fonts": fonts,
    });
    if let Some(base) = view.base.clone() {
        // Compare against the disk baseline only when it differs from the view.
        if files::digest(&base) != view.revision {
            options["_has_base"] = serde_json::json!(true);
        }
    }
    if view.stale {
        // Never run the engine for a stale revision; report it explicitly.
        return Ok(Json(serde_json::json!({
            "schema": "harness-office-ppt-diagnosis/1",
            "revision": view.revision,
            "requested_revision": view.requested_revision,
            "disk_revision": view.disk_revision,
            "stale": true,
            "pages": [],
            "summary": { "errors": 0, "warnings": 0, "pre_existing": 0, "introduced": 0 },
        })));
    }
    let base = view.base.clone();
    let base_for_compare = match (
        options.get("_has_base").and_then(|v| v.as_bool()),
        base.as_ref(),
    ) {
        (Some(true), Some(bytes)) => Some(bytes.clone()),
        _ => None,
    };
    options.as_object_mut().map(|obj| obj.remove("_has_base"));
    let bytes = view.bytes.clone();
    let report = harness_core::tools::office_author::runtime::diagnose_slides(
        bytes,
        options,
        base_for_compare,
    )
    .await
    .map_err(|error| bad_request(error.to_string()))?;
    let mut report = report;
    if let Some(obj) = report.as_object_mut() {
        obj.insert(
            "disk_revision".into(),
            serde_json::json!(view.disk_revision),
        );
        obj.insert(
            "requested_revision".into(),
            serde_json::json!(view.requested_revision),
        );
    }
    Ok(Json(report))
}

/// Read-only workbook view for the Excel grid (Univer adapter): sheets,
/// cells, merges, styles, number formats, dimension, protection and the
/// formula trust state per cell. Bound to a view revision like diagnosis:
/// a request for an older revision returns `stale:true` with no view so the
/// grid never renders bytes that no longer match the session.
#[derive(Deserialize, Default)]
struct XlsxViewQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    doc: Option<String>,
    #[serde(default)]
    revision: Option<String>,
}

async fn document_xlsx_view(
    Extension(ws): Extension<Ws>,
    Query(q): Query<XlsxViewQuery>,
) -> ApiResult<Json<Value>> {
    let path = if let Some(path) = q.path.clone() {
        path
    } else if let Some(doc) = q.doc.as_deref() {
        ws.documents.path_of(doc).map_err(doc_api_error)?
    } else {
        return Err(bad_request("需要 path 或 doc 参数"));
    };
    if !path.to_ascii_lowercase().ends_with(".xlsx") {
        return Err(bad_request("仅支持 XLSX 网格视图"));
    }
    let revision = q.revision.clone().unwrap_or_default();
    let source = blocking_doc(move || {
        ws.documents
            .xlsx_view_source(q.doc.as_deref(), &path, &revision)
    })
    .await?;
    if source.stale {
        return Ok(Json(serde_json::json!({
            "schema": "harness-xlsx-view/1",
            "revision": source.revision,
            "requested_revision": source.requested_revision,
            "disk_revision": source.disk_revision,
            "stale": true,
        })));
    }
    let mut view = harness_core::tools::office_author::runtime::load_xlsx_view(source.bytes)
        .await
        .map_err(|error| bad_request(error.to_string()))?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("revision".into(), serde_json::json!(source.revision));
        obj.insert(
            "disk_revision".into(),
            serde_json::json!(source.disk_revision),
        );
        obj.insert("stale".into(), serde_json::json!(false));
        obj.insert(
            "base_revision".into(),
            serde_json::json!(source.base_revision),
        );
    }
    Ok(Json(view))
}

/// Read-only DOCX view for the Word editor: blocks, runs, styles, numbering,
/// tables, media, hyperlinks, sections/header/footer and protection flags.
/// Bound to a view revision like the XLSX view: an older revision returns
/// `stale:true` with no blocks.
#[derive(Deserialize, Default)]
struct DocxViewQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    doc: Option<String>,
    #[serde(default)]
    revision: Option<String>,
}

async fn document_docx_view(
    Extension(ws): Extension<Ws>,
    Query(q): Query<DocxViewQuery>,
) -> ApiResult<Json<Value>> {
    let path = if let Some(path) = q.path.clone() {
        path
    } else if let Some(doc) = q.doc.as_deref() {
        ws.documents.path_of(doc).map_err(doc_api_error)?
    } else {
        return Err(bad_request("需要 path 或 doc 参数"));
    };
    if !path.to_ascii_lowercase().ends_with(".docx") {
        return Err(bad_request("仅支持 DOCX 文档视图"));
    }
    let revision = q.revision.clone().unwrap_or_default();
    let source = blocking_doc(move || {
        ws.documents.view_source_for(
            harness_workspace::documents::DocumentFormat::Docx,
            q.doc.as_deref(),
            &path,
            &revision,
        )
    })
    .await?;
    if source.stale {
        return Ok(Json(serde_json::json!({
            "schema": "harness-docx-view/2",
            "revision": source.revision,
            "requested_revision": source.requested_revision,
            "disk_revision": source.disk_revision,
            "stale": true,
        })));
    }
    let mut view = harness_core::tools::office_author::runtime::parse_docx_view(source.bytes)
        .await
        .map_err(|error| bad_request(error.to_string()))?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("revision".into(), serde_json::json!(source.revision));
        obj.insert(
            "disk_revision".into(),
            serde_json::json!(source.disk_revision),
        );
        obj.insert("stale".into(), serde_json::json!(false));
        obj.insert(
            "base_revision".into(),
            serde_json::json!(source.base_revision),
        );
    }
    Ok(Json(view))
}

#[derive(Deserialize, Default)]
struct DocumentInspectQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    doc: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
}

async fn document_inspect(
    Extension(ws): Extension<Ws>,
    Query(q): Query<DocumentInspectQuery>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || {
        ws.documents
            .inspect_doc(q.doc.as_deref(), q.path.as_deref(), q.client_id.as_deref())
    })
    .await
    .map(|result| Json(json!(result)))
}

async fn document_inspect_doc(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentClientRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || {
        ws.documents
            .inspect_doc(Some(&doc), None, req.client_id.as_deref())
    })
    .await
    .map(|result| Json(json!(result)))
}

async fn document_txn(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<TxnRequest>,
) -> ApiResult<Json<Value>> {
    ws.documents
        .transaction(&doc, req)
        .await
        .map(|result| Json(json!(result)))
        .map_err(doc_api_error)
}

async fn document_prepare(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<TxnRequest>,
) -> ApiResult<Json<Value>> {
    ws.documents
        .prepare_candidate(&doc, req)
        .await
        .map(|result| Json(json!(result)))
        .map_err(doc_api_error)
}

#[derive(Deserialize, Default)]
struct DocumentOpIdRequest {
    #[serde(default)]
    op_id: String,
    #[serde(default)]
    client_id: Option<String>,
}

async fn document_commit(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentOpIdRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || {
        ws.documents
            .commit_candidate(&doc, &req.op_id, req.client_id.as_deref())
    })
    .await
    .map(|result| Json(json!(result)))
}

async fn document_reject(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentOpIdRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || ws.documents.reject_candidate(&doc, &req.op_id))
        .await
        .map(|result| Json(json!(result)))
}

async fn document_undo(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentClientRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || ws.documents.undo_last_ai(&doc, req.client_id.as_deref()))
        .await
        .map(|result| Json(json!(result)))
}

/// Undo the most recent transaction (manual region batch or AI change) as a
/// new version. Each apply_cells batch is one version, so this reverts a
/// whole pasted/filled/cleared/style range in one step without touching any
/// later edit (there is none: it only ever reverts the latest version).
async fn document_undo_last(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentClientRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || {
        ws.documents
            .undo_last_change(&doc, req.client_id.as_deref())
    })
    .await
    .map(|result| Json(json!(result)))
}

/// P5: read the effective rollout status (matrix, per-format switches with
/// reasons, runtime availability, rollback log, compatibility notes).
async fn document_office_status(Extension(ws): Extension<Ws>) -> ApiResult<Json<Value>> {
    blocking(move || Ok(ws.documents.office_status()))
        .await
        .map(Json)
}

async fn document_switches(Extension(ws): Extension<Ws>) -> ApiResult<Json<Value>> {
    blocking(move || Ok(ws.documents.office_status()))
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct DocumentSwitchRequest {
    format: String,
    capability: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    remove: bool,
}

/// Change one switch (persisted to the config file; env vars still win).
/// The response contains the admin-readable reason and the new matrix.
async fn document_set_switch(
    Extension(ws): Extension<Ws>,
    Json(req): Json<DocumentSwitchRequest>,
) -> ApiResult<Json<Value>> {
    let state = match (&req.state, req.enabled) {
        (Some(text), _) => Some(
            harness_workspace::documents::SwitchState::parse(text).ok_or_else(|| {
                doc_api_error(DocError::InvalidInput(format!(
                    "未知开关状态: {text}（可用 enabled/disabled/trial）"
                )))
            })?,
        ),
        (None, Some(true)) => Some(harness_workspace::documents::SwitchState::Enabled),
        (None, Some(false)) => Some(harness_workspace::documents::SwitchState::Disabled),
        (None, None) => None,
    };
    blocking_doc(move || {
        ws.documents
            .set_switch(&req.format, &req.capability, state, req.remove)
    })
    .await
    .map(Json)
}

#[derive(Deserialize, Default)]
struct DocumentRollbackRequest {
    #[serde(default)]
    client_id: Option<String>,
}

/// Roll one session back to the legacy Rust write backend (refuses active
/// sessions, pins their draft; reopens clean sessions from verified disk bytes).
async fn document_rollback(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentRollbackRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || {
        ws.documents
            .rollback_session(&doc, req.client_id.as_deref())
    })
    .await
    .map(|value| Json(json!(value)))
}

#[derive(Deserialize)]
struct FormatRollbackRequest {
    format: String,
    #[serde(default)]
    client_id: Option<String>,
}

/// Format-level rollback: disable Node writeback for the format and roll back
/// every open session of that format to the legacy Rust writer.
async fn document_rollback_format(
    Extension(ws): Extension<Ws>,
    Json(req): Json<FormatRollbackRequest>,
) -> ApiResult<Json<Value>> {
    blocking_doc(move || {
        ws.documents
            .rollback_format(&req.format, req.client_id.as_deref())
    })
    .await
    .map(|value| Json(json!(value)))
}

#[derive(Deserialize)]
struct DocumentBackendRequest {
    backend: String,
    #[serde(default)]
    client_id: Option<String>,
}

async fn document_backend(
    Extension(ws): Extension<Ws>,
    Path(doc): Path<String>,
    Json(req): Json<DocumentBackendRequest>,
) -> ApiResult<Json<Value>> {
    let backend = match req.backend.as_str() {
        "rust" => WriteBackend::Rust,
        "node" => WriteBackend::Node,
        other => {
            return Err(doc_api_error(DocError::InvalidInput(format!(
                "未知的写入后端: {other}"
            ))));
        }
    };
    blocking_doc(move || {
        ws.documents
            .set_backend(&doc, backend, req.client_id.as_deref())
    })
    .await
    .map(|snapshot| Json(json!(snapshot)))
}

async fn events(
    Extension(ws): Extension<Ws>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = futures::stream::unfold(ws.watch.events.subscribe(), |mut rx| async move {
        let value = match rx.recv().await {
            Ok(change) => {
                let mut value =
                    json!({"type": format!("workspace.{}", change.kind), "path": change.path});
                if let Some(doc_id) = change.doc_id {
                    value["doc_id"] = json!(doc_id);
                }
                if let Some(view_revision) = change.view_revision {
                    value["view_revision"] = json!(view_revision);
                }
                if let Some(disk_revision) = change.disk_revision {
                    value["disk_revision"] = json!(disk_revision);
                }
                if let Some(origin) = change.origin {
                    value["origin"] = json!(origin);
                }
                value
            }
            Err(broadcast::error::RecvError::Lagged(_)) => json!({"type":"workspace.reset"}),
            Err(_) => return None,
        };
        Some((Ok(Event::default().data(value.to_string())), rx))
    });
    let initial =
        futures::stream::once(async { Ok(Event::default().data(r#"{"type":"workspace.reset"}"#)) });
    Sse::new(initial.chain(events)).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct ProjectChanges {
    project_id: String,
}

// A path can have a different baseline in each task. Return both ids so
// the client can open the right diff and ignore archived conversations.
async fn project_changes(
    State(state): State<Shared>,
    Extension(ws): Extension<Ws>,
    Query(q): Query<ProjectChanges>,
) -> Json<Vec<Value>> {
    let tasks: Vec<_> = state.tasks.lock().unwrap().values().cloned().collect();
    let mut changes = Vec::new();
    for task in tasks {
        if task.project_id().as_ref() != Some(&q.project_id) {
            continue;
        }
        let mut paths = std::collections::BTreeSet::new();
        for checkpoint in task.history.review_checkpoints() {
            paths.extend(
                checkpoint
                    .files
                    .keys()
                    .filter_map(|path| ws.files.relative(path)),
            );
        }
        if !paths.is_empty() {
            changes.push(json!({"session": task.session_id(), "task": task.id, "paths": paths}));
        }
    }
    Json(changes)
}

async fn changes(
    State(state): State<Shared>,
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
) -> ApiResult<Json<Value>> {
    let mut paths = BTreeMap::new();
    for path in ws.documents.editor_changes() {
        paths.insert(path, "editor");
    }
    let mut turns = Vec::new();
    if let Some(id) = q.task {
        let task = find_task(&state, id)?;
        for checkpoint in task.history.review_checkpoints() {
            for path in checkpoint.files.keys().filter_map(|p| ws.files.relative(p)) {
                paths.insert(path, "agent");
            }
        }
        turns = task.review_turns(&ws.files.path);
    }
    Ok(Json(
        json!({"tracked":paths,"recent":ws.watch.recent(),"turns":turns}),
    ))
}

async fn diff(
    State(state): State<Shared>,
    Extension(ws): Extension<Ws>,
    Query(q): Query<FileQuery>,
) -> ApiResult<Json<Value>> {
    let task = q.task.map(|id| find_task(&state, id)).transpose()?;
    blocking(move || {
        files::validate(&q.path)?;
        let (original, current) = if let Some(turn) = q.turn {
            let task = task.context("缺少对话编号")?;
            task.history
                .turn_versions(&turn, &task.review_root()?.join(&q.path))?
        } else {
            let original = task
                .map(|t| t.history.original(&ws.files.path.join(&q.path)))
                .transpose()?
                .flatten()
                .or_else(|| ws.documents.editor_original(&q.path))
                .context("没有修改前的快照")?;
            let current = match ws.files.read(&q.path, 2 * 1024 * 1024) {
                Err(e)
                    if e.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT) =>
                {
                    Vec::new()
                }
                other => other?,
            };
            (original, current)
        };
        let (old, new) = (
            std::str::from_utf8(&original)?,
            std::str::from_utf8(&current)?,
        );
        let diff = similar::TextDiff::configure()
            .timeout(Duration::from_millis(200))
            .diff_lines(old, new);
        let text = diff.unified_diff().context_radius(3).to_string();
        anyhow::ensure!(
            text.len() <= 1024 * 1024 && text.lines().take(5001).count() <= 5000,
            "差异超过 1 MiB 或 5000 行，请使用外部工具查看"
        );
        Ok(Json(json!({"diff":text})))
    })
    .await
}

async fn list_artifacts(Extension(ws): Extension<Ws>) -> ApiResult<Json<Vec<artifacts::Artifact>>> {
    blocking(move || ws.archive.list()).await.map(Json)
}
#[derive(Deserialize)]
struct Publish {
    task: Option<u64>,
    path: String,
    title: Option<String>,
    /// P5: expected digest of the file being published (refuses a changed file).
    revision: Option<String>,
    /// P5: quality/diagnosis report (JSON) bound to the snapshot digest.
    report: Option<Value>,
}
async fn publish(
    State(state): State<Shared>,
    Extension(ws): Extension<Ws>,
    Json(req): Json<Publish>,
) -> ApiResult<Json<artifacts::Artifact>> {
    let task = req.task.map(|id| find_task(&state, id)).transpose()?;
    let options = artifacts::PublishOptions {
        report: req.report,
        expected_revision: req.revision,
    };
    let session_id = task
        .as_ref()
        .and_then(|t| t.session_id())
        .unwrap_or_default();
    let archive = ws.archive.clone();
    let path = req.path;
    let title = req.title;
    let item = tokio::task::spawn_blocking(move || {
        archive.publish_with(path, title, session_id, "manual".into(), options)
    })
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .map_err(bad_request)?;
    if let Some(task) = task {
        task.push(json!({"type":"artifact.published","artifact":item}));
    }
    Ok(Json(item))
}

#[derive(Deserialize)]
struct ArtifactRevisionsQuery {
    path: String,
}

/// List immutable publication snapshots for one workspace path (history).
async fn artifact_revisions(
    Extension(ws): Extension<Ws>,
    Query(q): Query<ArtifactRevisionsQuery>,
) -> ApiResult<Json<Vec<artifacts::Artifact>>> {
    blocking(move || ws.archive.revisions(&q.path))
        .await
        .map(Json)
}

/// Verify a publication snapshot's digest and bound report digest.
async fn artifact_verify(
    Extension(ws): Extension<Ws>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    blocking(move || {
        let (artifact, report_ok) = ws.archive.verify(&id)?;
        Ok(json!({
            "id": artifact.id,
            "path": artifact.path,
            "version": artifact.version,
            "sha256": artifact.sha256,
            "digest_ok": true,
            "report_sha256": artifact.report_sha256,
            "report_ok": report_ok,
            "read_only": artifact.read_only,
            "office_verified": artifact.office_verified,
            "proof_read_only": artifact.proof_read_only,
            "quality": artifact.quality,
        }))
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
struct ArtifactSaveAs {
    path: String,
}

/// "另存历史版本": copy an immutable snapshot to a new workspace path
/// (create-only; never overwrites the current original).
async fn artifact_save_as(
    Extension(ws): Extension<Ws>,
    Path(id): Path<String>,
    Json(req): Json<ArtifactSaveAs>,
) -> ApiResult<Json<Value>> {
    blocking(move || {
        let target = ws.archive.save_snapshot_as(&id, &req.path)?;
        Ok(json!({"path": target, "revision": files::digest(&ws.files.read(&target, MAX_BYTES)?)}))
    })
    .await
    .map(Json)
}

async fn terminal(Extension(ws): Extension<Ws>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(256 * 1024)
        .on_upgrade(move |socket| shell(socket, ws))
}
#[derive(Deserialize)]
struct Resize {
    cols: u16,
    rows: u16,
}
async fn shell(mut socket: WebSocket, ws: Ws) {
    let Ok(Ok(mut pty)) =
        tokio::task::spawn_blocking(move || Terminal::start(&ws.files.path)).await
    else {
        let _ = socket.send(Message::Text("无法启动本机终端".into())).await;
        return;
    };
    loop {
        tokio::select! {
            chunk = pty.output.recv() => {
                let Some(chunk) = chunk else { break };
                if socket.send(Message::Binary(chunk.into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Binary(data))) => {
                    if pty.write(data.to_vec()).is_err() { break; }
                }
                Some(Ok(Message::Text(value))) => {
                    if let Ok(size) = serde_json::from_str::<Resize>(&value) {
                        let _ = pty.resize(size.cols, size.rows);
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => break,
            }
        }
    }
    tokio::task::spawn_blocking(move || drop(pty));
}

async fn browser_rpc(Extension(ws): Extension<Ws>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(8 * 1024 * 1024)
        .on_upgrade(move |socket| async move { ws.browser.serve(socket).await })
}
