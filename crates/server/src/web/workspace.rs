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
    files::{self, Files, MAX_BYTES},
    scheduling,
    terminal::Terminal,
    watch::Watch,
};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::Path as FsPath,
    time::Duration,
};
use tokio::sync::broadcast;

pub struct Workspace {
    pub files: Arc<Files>,
    pub archive: Arc<Archive>,
    pub browser: Arc<browser::Bridge>,
    watch: Watch,
    edits: Mutex<HashMap<String, Vec<u8>>>,
    pdf_cache: Mutex<HashMap<String, Vec<u8>>>,
    managed: bool,
}
type Ws = Arc<Workspace>;

impl Workspace {
    pub fn open(home: &FsPath) -> Result<Ws> {
        let files = Arc::new(Files::open(&std::env::current_dir()?)?);
        let archive = Arc::new(Archive::open(home, files.clone())?);
        let watch = Watch::start(files.clone())?;
        let managed = home
            .join("workspaces")
            .canonicalize()
            .is_ok_and(|base| files.path.parent() == Some(&base));
        Ok(Arc::new(Self {
            files,
            archive,
            browser: Arc::default(),
            watch,
            managed,
            edits: Mutex::default(),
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
    blocking(move || {
        let requested_mode = q.mode.clone();
        let (path, bytes) = read(&ws, q)?;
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
    let _guard = scheduling::acquire(scheduling::Access::Workspace)
        .await
        .map_err(bad_request)?;
    blocking(move || {
        let prior = ws.files.read(&q.path, 2 * 1024 * 1024)?;
        ws.files.write(&q.path, &bytes, Some(&revision))?;
        let mut edits = ws.edits.lock().unwrap();
        if edits.len() < 50 {
            edits.entry(q.path).or_insert(prior);
        }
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
    let _guard = scheduling::acquire(scheduling::Access::Workspace)
        .await
        .map_err(bad_request)?;
    blocking(move || {
        files::validate(&q.path)?;
        let prior = ws.files.read(&q.path, MAX_BYTES)?;
        anyhow::ensure!(
            files::digest(&prior) == req.revision,
            "磁盘文件已更新，请重新加载后再保存"
        );
        let (bytes, _) = office_edit::process(&prior, &q.path, &req.edits)?;
        ws.files.write(&q.path, &bytes, Some(&req.revision))?;
        if !req.edits.is_empty() {
            let mut tracked = ws.edits.lock().unwrap();
            if tracked.len() < 50 {
                tracked.entry(q.path).or_insert(prior);
            }
        }
        Ok(Json(json!({"revision":files::digest(&bytes)})))
    })
    .await
    .map_err(|e| {
        let (status, body) = e;
        if body
            .0
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("磁盘文件已更新"))
        {
            (StatusCode::CONFLICT, body)
        } else {
            (status, body)
        }
    })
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
    blocking(move || {
        ws.files.move_file(&req.from, &req.to)?;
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

async fn events(
    Extension(ws): Extension<Ws>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = futures::stream::unfold(ws.watch.events.subscribe(), |mut rx| async move {
        let value = match rx.recv().await {
            Ok(change) => json!({"type":format!("workspace.{}",change.kind),"path":change.path}),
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
        for checkpoint in task.history.checkpoints() {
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
    for path in ws.edits.lock().unwrap().keys() {
        paths.insert(path.clone(), "editor");
    }
    let mut turns = Vec::new();
    if let Some(id) = q.task {
        let task = find_task(&state, id)?;
        for checkpoint in task.history.checkpoints() {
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
                .or_else(|| ws.edits.lock().unwrap().get(&q.path).cloned())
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
}
async fn publish(
    State(state): State<Shared>,
    Extension(ws): Extension<Ws>,
    Json(req): Json<Publish>,
) -> ApiResult<Json<artifacts::Artifact>> {
    let task = req.task.map(|id| find_task(&state, id)).transpose()?;
    artifacts::publish(
        ws.archive.clone(),
        task,
        req.path,
        req.title,
        "manual".into(),
    )
    .await
    .map(Json)
    .map_err(bad_request)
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
