//! Web frontend: `harness --web[=ADDR]` serves a browser UI (and the JSON
//! API behind it) for configuring model gateways, dispatching tasks to the
//! main agent or a subagent type, and calling tools directly.
//!
//! The API can run shell commands, so it is guarded: every API request needs
//! a token (`HARNESS_WEB_TOKEN`, or one generated at startup), since other
//! users of the machine can reach a loopback port too; on loopback, requests
//! must also name a loopback host (no DNS rebinding); state-changing
//! requests must carry an `X-Harness` header, which a cross-site form or
//! script cannot send without a CORS preflight.

mod plugins;
mod tasks;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context, Result, anyhow, bail};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::agent::Agent;
use crate::extensions::skills::Skill;
use crate::llm::{Client, Effort, Providers};
use crate::mentions;
use crate::settings::{self, Settings};
use crate::subagent::{AgentDef, AgentTool, Forks, MessageAgentTool, Reporter, StopAgentTool};
use crate::tools::{FileTracker, ToolRegistry};

use tasks::{Task, Work};

const INDEX_HTML: &str = include_str!("index.html");
pub const DEFAULT_ADDR: &str = "127.0.0.1:8787";

/// Everything the server needs from startup.
pub struct Setup {
    /// `Err` when no provider could be loaded; the UI can fix the config.
    pub providers: Result<Providers>,
    /// Built-in, skill and MCP tools; the `agent` tool is added here, since
    /// it depends on the providers. Direct tool calls share its `read` /
    /// `write` file tracker.
    pub tools: ToolRegistry,
    pub skills: Arc<Vec<Skill>>,
    pub agent_defs: Arc<Vec<AgentDef>>,
    /// MCP server statuses, as shown in the UI.
    pub mcp: Value,
    /// The enabled plugins, as shown in the UI.
    pub plugins: Value,
    pub reporter: Reporter,
    /// Runs skills that fork, with the current `agent` tool.
    pub forks: Forks,
}

/// The parts that change when the providers are reloaded.
struct Live {
    /// The default client and the `agent` tool built on it, or why no
    /// provider could be loaded.
    model: Result<(Client, Arc<AgentTool>), String>,
    /// `base_tools` plus the `agent` tool.
    tools: ToolRegistry,
}

impl Live {
    fn client(&self) -> ApiResult<&Client> {
        self.model.as_ref().map(|(client, _)| client).map_err(|e| {
            bad_request(format!("no usable model: {e}; configure one on the Models page"))
        })
    }
}

struct AppState {
    base_tools: ToolRegistry,
    skills: Arc<Vec<Skill>>,
    agent_defs: Arc<Vec<AgentDef>>,
    mcp: Value,
    plugins: Value,
    reporter: Reporter,
    forks: Forks,
    live: RwLock<Live>,
    tasks: Mutex<BTreeMap<u64, Arc<Task>>>,
    next_id: AtomicU64,
    token: String,
    /// Listening on loopback only: requests must name a loopback host.
    loopback: bool,
}

type Shared = Arc<AppState>;

/// `--web` or `--web=ADDR` among the arguments. Nothing else may be given
/// with it.
pub fn parse_flag(args: &[String]) -> Result<Option<String>> {
    let Some(flag) = args.iter().find(|a| *a == "--web" || a.starts_with("--web=")) else {
        return Ok(None);
    };
    if args.len() > 1 {
        bail!("--web takes no other arguments");
    }
    let addr = flag.strip_prefix("--web=").unwrap_or(DEFAULT_ADDR);
    Ok(Some(addr.to_string()))
}

pub async fn serve(addr: &str, setup: Setup) -> Result<()> {
    let addr: SocketAddr = tokio::net::lookup_host(addr)
        .await
        .with_context(|| format!("resolving {addr}"))?
        .next()
        .ok_or_else(|| anyhow!("{addr} resolves to no address"))?;
    let loopback = addr.ip().is_loopback();
    let token = std::env::var("HARNESS_WEB_TOKEN").ok().filter(|t| !t.is_empty()).unwrap_or_else(crate::util::random_token);

    let live = build_live(&setup.tools, &setup.agent_defs, &setup.reporter, &setup.forks, setup.providers);
    if let Err(e) = &live.model {
        eprintln!("\x1b[33mno usable model yet ({e}); configure one in the web UI\x1b[0m");
    }
    let state = Arc::new(AppState {
        base_tools: setup.tools,
        skills: setup.skills,
        agent_defs: setup.agent_defs,
        mcp: setup.mcp,
        plugins: setup.plugins,
        reporter: setup.reporter,
        forks: setup.forks,
        live: RwLock::new(live),
        tasks: Mutex::new(BTreeMap::new()),
        next_id: AtomicU64::new(1),
        token,
        loopback,
    });

    let app = Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route("/api/info", get(info))
        .route("/api/config", post(save_config))
        .route("/api/tools", get(list_tools))
        .route("/api/tools/{name}", post(call_tool))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/{id}", get(get_task).delete(delete_task))
        .route("/api/tasks/{id}/messages", post(send_message))
        .route("/api/tasks/{id}/model", post(switch_model))
        .route("/api/tasks/{id}/effort", post(set_task_effort))
        .route("/api/tasks/{id}/subagent-model", post(set_task_subagent_model))
        .route("/api/tasks/{id}/cancel", post(cancel_task))
        .route("/api/tasks/{id}/fork", post(fork_task))
        .route("/api/tasks/{id}/events", get(task_events))
        .route("/api/tasks/{id}/subagents", get(list_subagents))
        .route("/api/tasks/{id}/subagents/{agent_id}/stop", post(stop_subagent))
        .route("/api/tasks/{id}/permissions/{question}", post(answer_permission))
        .route("/api/tasks/{id}/questions/{question}", post(answer_question))
        .route("/api/tasks/{id}/checkpoints", get(list_checkpoints))
        .route("/api/tasks/{id}/rewind", post(rewind_task))
        .route("/api/sessions", get(list_sessions))
        .route("/api/sessions/{id}", delete(delete_session))
        .route("/api/sessions/{id}/resume", post(resume_session))
        .route("/api/sessions/{id}/fork", post(fork_session))
        .route("/api/tasks/{id}/mode", post(set_mode))
        .route("/api/plugins", get(plugins::list_plugins))
        .route("/api/plugins/marketplaces", get(plugins::list_marketplaces))
        .route("/api/plugins/available", get(plugins::list_available))
        .route("/api/plugins/details", get(plugins::plugin_details))
        .route("/api/plugins/install", post(plugins::install_plugin))
        .route("/api/plugins/uninstall", post(plugins::uninstall_plugin))
        .route("/api/plugins/enable", post(plugins::set_plugin_enabled))
        .route("/api/plugins/disable", post(plugins::set_plugin_enabled))
        .route("/api/plugins/configure", post(plugins::configure_plugin))
        .route("/api/plugins/update", post(plugins::update_plugins))
        .route("/api/plugins/marketplaces/add", post(plugins::add_marketplace))
        .route("/api/plugins/marketplaces/remove", post(plugins::remove_marketplace))
        .fallback(spa_fallback)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("binding {addr}"))?;
    let shown = if loopback { format!("http://localhost:{}", addr.port()) } else { format!("http://{addr}") };
    println!("harness web UI: {shown}/#token={}", state.token);
    println!("\x1b[90mCtrl-C to stop\x1b[0m");
    // Open event streams never finish, so stop without waiting for them.
    tokio::select! {
        result = axum::serve(listener, app) => result.context("web server failed")?,
        _ = tokio::signal::ctrl_c() => {}
    }
    for task in state.tasks.lock().unwrap().values() {
        task.cancel();
    }
    Ok(())
}

fn build_live(
    base: &ToolRegistry,
    defs: &Arc<Vec<AgentDef>>,
    reporter: &Reporter,
    forks: &Forks,
    providers: Result<Providers>,
) -> Live {
    let mut tools = base.clone();
    let model = providers.and_then(Client::new).map_err(|e| format!("{e:#}")).map(|client| {
        let agent_tool = Arc::new(AgentTool::new(defs.clone(), base.clone(), client.clone(), reporter.clone()));
        forks.set(&agent_tool);
        tools.register_arc(agent_tool.clone());
        tools.register(MessageAgentTool);
        tools.register(StopAgentTool);
        tools.register(crate::tools::fork::ForkSessionTool);
        (client, agent_tool)
    });
    Live { model, tools }
}

/// The tool set for a task's agent: a subagent type's own set, or every
/// tool; the file tools share the task's own file tracker.
fn task_tools(live: &Live, def: Option<&AgentDef>, files: &FileTracker) -> ToolRegistry {
    let mut tools = match (def, &live.model) {
        (Some(def), Ok((_, agent_tool))) => agent_tool.registry_for(def),
        _ => live.tools.clone(),
    };
    tools.track_files(files);
    tools
}

// ---------------------------------------------------------------------------
// Single-page fallback

/// Serves the UI's one page for any path but `/api/…`, so page addresses
/// like `/plugins` open the UI (which then shows that page) instead of a
/// 404; unknown API paths stay 404s.
async fn spa_fallback(req: Request) -> Response {
    if req.uri().path().starts_with("/api/") {
        return (StatusCode::NOT_FOUND, "404 Not Found").into_response();
    }
    Html(INDEX_HTML).into_response()
}

// ---------------------------------------------------------------------------
// Request guard

fn is_loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1") || name.ends_with(".localhost")
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(state): State<Shared>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    // A loopback-only server rejects other host names (DNS rebinding).
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if state.loopback && !is_loopback_host(host) {
        return (StatusCode::FORBIDDEN, "host not allowed").into_response();
    }
    if req.uri().path().starts_with("/api/") {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "));
        // EventSource cannot set headers, so the token may come as `?token=`.
        let query = req.uri().query().unwrap_or("");
        let from_query = query.split('&').find_map(|kv| kv.strip_prefix("token="));
        let given = bearer.or(from_query).unwrap_or("");
        if !constant_time_eq(given.as_bytes(), state.token.as_bytes()) {
            return api_error(StatusCode::UNAUTHORIZED, "missing or wrong token; open the URL the server printed at startup").into_response();
        }
        if req.method() != Method::GET && !headers.contains_key("x-harness") {
            return api_error(StatusCode::FORBIDDEN, "missing X-Harness header").into_response();
        }
    }
    next.run(req).await
}

// ---------------------------------------------------------------------------
// Errors

type ApiResult<T> = Result<T, (StatusCode, Json<Value>)>;

fn api_error(status: StatusCode, message: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

fn bad_request(message: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    api_error(StatusCode::BAD_REQUEST, message)
}

fn find_task(state: &AppState, id: u64) -> ApiResult<Arc<Task>> {
    state.tasks.lock().unwrap().get(&id).cloned().ok_or_else(|| api_error(StatusCode::NOT_FOUND, "no such task"))
}

// ---------------------------------------------------------------------------
// Info and model configuration

/// First and last few characters of a secret.
fn mask(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 10 {
        return "••••".into();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

fn providers_json(providers: &Providers) -> Value {
    let list: Vec<Value> = providers
        .names()
        .into_iter()
        .filter_map(|name| {
            let p = providers.provider(name)?;
            Some(json!({
                "name": name,
                "protocol": p.protocol.as_str(),
                "base_url": p.base_url,
                "api_key": p.api_key.as_deref().map(mask),
                "models": p.models.keys().collect::<Vec<_>>(),
            }))
        })
        .collect();
    let mut multimodal = Map::new();
    let mut record = |spec: &str| {
        if let Ok(target) = providers.target(spec) {
            multimodal.insert(spec.to_string(), json!(target.multimodal()));
        }
    };
    for name in providers.names() {
        if let Some(p) = providers.provider(name) {
            for model in p.models.keys() {
                record(&format!("{name}/{model}"));
            }
        }
    }
    for spec in [Some(&providers.default_model), providers.subagent_model.as_ref(), providers.advisor_model.as_ref()]
        .into_iter()
        .flatten()
    {
        record(spec);
    }
    json!({
        "default_model": providers.default_model,
        "subagent_model": providers.subagent_model,
        "advisor_model": providers.advisor_model,
        "effort": providers.effort.as_str(),
        "providers": list,
        "models": providers.listed_models(),
        "multimodal": multimodal,
    })
}

async fn info(State(state): State<Shared>) -> Json<Value> {
    let path = settings::path();
    let text = path.and_then(|p| std::fs::read_to_string(p).ok());
    let live = state.live.read().unwrap();
    let agents: Vec<Value> = state
        .agent_defs
        .iter()
        .map(|d| {
            json!({
                "name": d.name,
                "description": d.description,
                "permission": d.permission.as_str(),
                "tools": d.tools,
                "model": d.model,
                "source": d.path.as_ref().map(|p| p.display().to_string()),
            })
        })
        .collect();
    let skills: Vec<Value> = state
        .skills
        .iter()
        .filter(|s| s.user_invocable)
        .map(|s| json!({"name": s.name, "description": s.description, "dir": s.dir.display().to_string()}))
        .collect();
    Json(json!({
        "cwd": std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
        "config": {
            "path": path.map(|p| std::path::absolute(p).unwrap_or(p.into()).display().to_string()),
            "text": text,
            "error": live.model.as_ref().err(),
            "active": live.model.as_ref().ok().map(|(c, _)| providers_json(c.providers())),
            // The DeepSeek web tools' key, on its own from the providers'.
            "deepseek": crate::tools::deepseek::active().map(|(source, key)| json!({"source": source, "api_key": mask(&key)})),
        },
        "agents": agents,
        "skills": skills,
        "mcp": state.mcp,
        "plugins": state.plugins,
    }))
}

#[derive(Deserialize)]
struct SaveConfig {
    text: String,
}

/// Validates the edited settings file with the environment, saves it and
/// switches to the new providers. MCP servers and the sandbox are set up at
/// startup, so changes to those apply on the next start.
async fn save_config(State(state): State<Shared>, Json(req): Json<SaveConfig>) -> ApiResult<Json<Value>> {
    let path = settings::path().ok_or_else(|| bad_request("no settings file: HOME is not set"))?;
    let settings = Settings::parse(&req.text).map_err(|e| bad_request(format!("{e:#}")))?;
    let providers = Providers::from_settings(&settings).map_err(|e| bad_request(format!("{e:#}")))?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| bad_request(format!("creating {}: {e}", dir.display())))?;
    }
    settings::write_private(path, &req.text).map_err(|e| bad_request(format!("writing {}: {e}", path.display())))?;
    crate::tools::bash::hide_env(settings.credential_vars());
    crate::tools::deepseek::configure(settings.deepseek.as_ref());

    let live = build_live(&state.base_tools, &state.agent_defs, &state.reporter, &state.forks, Ok(providers));
    // Idle tasks move to the new providers, keeping their model if it still
    // resolves; running ones keep the old config for this conversation.
    let tasks: Vec<Arc<Task>> = state.tasks.lock().unwrap().values().cloned().collect();
    let mut skipped = 0;
    if let Ok((client, _)) = &live.model {
        for task in tasks {
            let Ok(mut agent) = task.agent.try_lock() else {
                skipped += 1;
                continue;
            };
            task.set_client(&mut agent, task.current_client(client));
            agent.set_tools(task_tools(&live, task.def.as_ref(), &task.files));
        }
    }
    *state.live.write().unwrap() = live;
    let info = info(State(state)).await.0;
    Ok(Json(json!({"info": info, "running_tasks_kept_old_config": skipped})))
}

// ---------------------------------------------------------------------------
// Tools

async fn list_tools(State(state): State<Shared>) -> Json<Value> {
    let live = state.live.read().unwrap();
    let tools: Vec<Value> = live
        .tools
        .definitions()
        .into_iter()
        .map(|d| {
            let read_only = live.tools.get(&d.name).is_some_and(|t| t.read_only());
            json!({"name": d.name, "description": d.description, "schema": d.input_schema, "read_only": read_only})
        })
        .collect();
    Json(Value::Array(tools))
}

#[derive(Deserialize)]
struct CallTool {
    #[serde(default)]
    input: Value,
}

async fn call_tool(
    State(state): State<Shared>,
    Path(name): Path<String>,
    Json(req): Json<CallTool>,
) -> ApiResult<Json<Value>> {
    let tool = state.live.read().unwrap().tools.get(&name).cloned();
    let tool = tool.ok_or_else(|| api_error(StatusCode::NOT_FOUND, format!("unknown tool {name}")))?;
    let input = if req.input.is_null() { json!({}) } else { req.input };
    let started = std::time::Instant::now();
    let out = tool.run(input).await;
    Ok(Json(json!({
        "content": out.content,
        "is_error": out.is_error,
        "images": out.images,
        "elapsed_ms": started.elapsed().as_millis() as u64,
    })))
}

// ---------------------------------------------------------------------------
// Tasks

/// An image pasted into a prompt, standing in for it as `[Image #n]` the
/// way the CLI's Ctrl+V pastes one: `n` the number the placeholder in the
/// prompt carries, and `data` the image base64-encoded.
#[derive(Deserialize)]
struct PastedImage {
    n: usize,
    media_type: String,
    data: String,
}

/// The image types the API takes, as the CLI's clipboard reads them.
const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// The pasted images whose `[Image #n]` placeholder `line` still holds,
/// resolved to their attachments.
fn pasted_attachments(line: &str, images: &[PastedImage]) -> Result<Vec<mentions::Attachment>> {
    let mut out = Vec::new();
    for image in images {
        if !line.contains(&mentions::image_placeholder(image.n)) {
            continue;
        }
        if !IMAGE_TYPES.contains(&image.media_type.as_str()) {
            bail!("the pasted image #{} is a {}, not an image the API takes", image.n, image.media_type);
        }
        let bytes = BASE64
            .decode(image.data.as_bytes())
            .map_err(|e| anyhow!("the pasted image #{}: {e}", image.n))?;
        if bytes.len() as u64 > mentions::MAX_IMAGE_BYTES {
            bail!("the pasted image #{} is over the {} limit", image.n, mentions::MAX_IMAGE_BYTES);
        }
        out.push(mentions::pasted_image(image.n, &image.media_type, &bytes));
    }
    Ok(out)
}

/// Rejects images and PDFs for a model whose `multimodal` is off.
fn check_multimodal(
    attachments: &[mentions::Attachment],
    model: &str,
    multimodal: bool,
) -> ApiResult<()> {
    let media = attachments.iter().flat_map(|a| a.blocks.iter()).any(|b| {
        matches!(b["type"].as_str(), Some("image" | "document"))
    });
    if media && !multimodal {
        return Err(bad_request(format!(
            "model {model} does not support multimodal input (images or PDFs); enable \"multimodal\" for it in settings or switch to another model"
        )));
    }
    Ok(())
}

/// What a task does for `line`: a turn on its message, where `/init` asks
/// for `AGENTS.md`, `/<skill> args` loads that skill (or runs it in a
/// subagent first, if it forks), `@path` mentions are attached and pasted
/// images resolve. Also returns the user event for the log.
async fn user_message(
    state: &AppState,
    line: &str,
    files: &FileTracker,
    images: &[PastedImage],
    model: &str,
    multimodal: bool,
) -> ApiResult<(Work, Value)> {
    let prompt = match line.strip_prefix('/') {
        Some(command) => {
            let (name, args) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
            if name == "init" {
                crate::prompt::init(args)
            } else {
                let skill = state
                    .skills
                    .iter()
                    .find(|s| s.name == name && s.user_invocable)
                    .ok_or_else(|| bad_request(format!("unknown skill /{name}")))?;
                let mut expanded = mentions::expand(line, files);
                expanded.attachments.extend(pasted_attachments(line, images).map_err(bad_request)?);
                check_multimodal(&expanded.attachments, model, multimodal)?;
                let attached = tasks::media_blocks(expanded.attachments.iter().flat_map(|a| a.blocks.iter()));
                let labels = expanded.attachments.iter().map(|a| a.label.clone()).collect::<Vec<_>>();
                let user = json!({"type":"user", "text":line, "warnings":expanded.warnings,
                    "attachments":labels, "images":attached});
                return Ok((Work::Skill(Box::new(skill.clone()), args.into(), expanded.into_content(line)), user));
            }
        }
        None => line.to_string(),
    };
    let mut expanded = mentions::expand(line, files);
    expanded.attachments.extend(pasted_attachments(line, images).map_err(bad_request)?);
    check_multimodal(&expanded.attachments, model, multimodal)?;
    let attached = tasks::media_blocks(expanded.attachments.iter().flat_map(|a| a.blocks.iter()));
    let event = json!({
        "type": "user",
        "text": line,
        "attachments": expanded.attachments.iter().map(|a| a.label.clone()).collect::<Vec<_>>(),
        "warnings": expanded.warnings,
        "images": attached,
    });
    Ok((Work::Turn(expanded.into_content(&prompt)), event))
}

fn title_for(prompt: &str) -> String {
    crate::util::ellipsize(prompt.lines().next().unwrap_or("").trim(), 60)
}

async fn list_tasks(State(state): State<Shared>) -> Json<Value> {
    let tasks = state.tasks.lock().unwrap();
    Json(Value::Array(tasks.values().rev().map(|t| t.summary()).collect()))
}

async fn get_task(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    Ok(Json(find_task(&state, id)?.summary()))
}

async fn list_subagents(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    Ok(Json(Value::Array(find_task(&state, id)?.subagents.list())))
}

async fn stop_subagent(
    State(state): State<Shared>,
    Path((id, agent_id)): Path<(u64, String)>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let stopped = task.subagents.stop(&agent_id, true).map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    Ok(Json(json!({"stopped": stopped})))
}

#[derive(Deserialize)]
struct PermissionAnswer {
    /// `allow`, `always` or `deny`.
    answer: String,
    message: Option<String>,
}

async fn answer_permission(
    State(state): State<Shared>,
    Path((id, question)): Path<(u64, u64)>,
    Json(req): Json<PermissionAnswer>,
) -> ApiResult<Json<Value>> {
    use crate::security::permissions::Answer;
    let task = find_task(&state, id)?;
    let answer = match req.answer.as_str() {
        "allow" => Answer::Allow,
        "always" => Answer::AllowAlways,
        "deny" => Answer::Deny(req.message.filter(|m| !m.trim().is_empty())),
        other => return Err(bad_request(format!("unknown answer `{other}` (allow, always or deny)"))),
    };
    if !task.answer(question, answer) {
        return Err(api_error(StatusCode::NOT_FOUND, "nothing waits for that answer"));
    }
    Ok(Json(json!({"answered": question})))
}

async fn answer_question(
    State(state): State<Shared>,
    Path((id, question)): Path<(u64, u64)>,
    Json(answer): Json<crate::tools::question::Answer>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    if !task.answer_question(question, answer).map_err(bad_request)? {
        return Err(api_error(StatusCode::NOT_FOUND, "nothing waits for that answer"));
    }
    Ok(Json(json!({"answered": question})))
}

async fn list_sessions(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let Some(store) = crate::session::Store::default_location() else { return Ok(Json(json!([]))) };
    let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
    let open: BTreeMap<String, u64> = state.tasks.lock().unwrap().values().filter_map(|t| Some((t.session_id()?, t.id))).collect();
    // The same set the CLI's `/resume` lists: every saved conversation in
    // this directory, newest first; a task holding one open says so.
    let sessions: Vec<Value> = store
        .list(&cwd)
        .into_iter()
        .map(|m| json!({
            "id": m.id, "title": m.title, "model": m.model, "messages": m.messages,
            "created": m.created, "updated": m.updated, "elapsed": m.elapsed, "cwd": m.cwd,
            "task": open.get(&m.id),
        }))
        .collect();
    Ok(Json(Value::Array(sessions)))
}

/// Goes on with a saved conversation in a new task, on the main agent; a
/// task that has it open already is returned instead.
async fn resume_session(State(state): State<Shared>, Path(session): Path<String>) -> ApiResult<Json<Value>> {
    resume_session_in(&state, &session).await
}

async fn resume_session_in(state: &Shared, session: &str) -> ApiResult<Json<Value>> {
    if let Some(task) = state.tasks.lock().unwrap().values().find(|t| t.session_id().as_deref() == Some(session)) {
        return Ok(Json(task.summary()));
    }
    let store = crate::session::Store::default_location().ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let (meta, messages) = store.load(session).map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    let files = FileTracker::default();
    let mut agent = {
        let live = state.live.read().unwrap();
        let client = live.client()?;
        let client = client.switch(&meta.model).unwrap_or_else(|_| client.clone());
        let tools = task_tools(&live, None, &files);
        let system = crate::prompt::main(&tools);
        Agent::new(client, tools, system)
    };
    agent.restore(messages);
    let mut notes = Vec::new();
    if let Some(dir) = crate::session::checkpoint::session_dir(&meta.id)
        && let Err(e) = agent.file_history().load(dir, agent.messages())
    {
        notes.push(format!("its checkpoints were not loaded: {e:#}"));
    }
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let elapsed = meta.elapsed;
    let task = Task::resumed(id, files, agent, state.forks.clone(), store, meta);
    {
        let agent = task.agent.lock().await;
        task.replay(&agent);
    }
    if elapsed > 0 {
        task.push(json!({"type": "done", "pending_tasks": 0, "elapsed_seconds": elapsed}));
    }
    for note in notes {
        task.push(json!({"type": "hook", "message": note}));
    }
    state.tasks.lock().unwrap().insert(id, task.clone());
    Ok(Json(task.summary()))
}

/// Saves a fork of `meta` and `messages` as a new session, then opens it as
/// an idle task on the main agent.
async fn fork_into_task(
    state: &Shared,
    store: crate::session::Store,
    meta: &crate::session::Meta,
    messages: &[crate::llm::Message],
) -> ApiResult<Json<Value>> {
    if messages.is_empty() {
        return Err(bad_request("nothing to fork: the conversation has no completed turns"));
    }
    let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
    let fork = crate::session::fork_meta(meta, cwd, messages.len());
    store.save(&fork, messages).map_err(|e| bad_request(format!("saving the forked session: {e:#}")))?;
    resume_session_in(state, &fork.id).await
}

/// Forks a saved conversation into a new idle task.
async fn fork_session(State(state): State<Shared>, Path(session): Path<String>) -> ApiResult<Json<Value>> {
    let store = crate::session::Store::default_location().ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let (meta, messages) = store.load(&session).map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    fork_into_task(&state, store, &meta, &messages).await
}

/// Forks a task's conversation into a new idle task.
async fn fork_task(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let (meta, messages) = {
        let agent = task
            .agent
            .try_lock()
            .map_err(|_| api_error(StatusCode::CONFLICT, "cannot fork while the task runs; wait until it is idle"))?;
        let messages = agent.conversation();
        let meta = crate::session::Meta {
            id: task.session_id().unwrap_or_default(),
            cwd: String::new(),
            title: task.title.clone(),
            model: agent.model().to_string(),
            created: 0,
            updated: 0,
            messages: messages.len(),
            elapsed: 0,
        };
        (meta, messages)
    };
    let store = crate::session::Store::default_location().ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    fork_into_task(&state, store, &meta, &messages).await
}

async fn list_checkpoints(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let agent = task.agent.try_lock().map_err(|_| api_error(StatusCode::CONFLICT, "the task is running"))?;
    Ok(Json(Value::Array(task.checkpoints(&agent))))
}

#[derive(Deserialize)]
struct Rewind {
    /// The checkpoint's `message`.
    message: usize,
    #[serde(default)]
    code: bool,
    #[serde(default)]
    conversation: bool,
}

async fn rewind_task(State(state): State<Shared>, Path(id): Path<u64>, Json(req): Json<Rewind>) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    if !req.code && !req.conversation {
        return Err(bad_request("say what to restore: code, conversation or both"));
    }
    let mut agent = task.agent.try_lock().map_err(|_| api_error(StatusCode::CONFLICT, "cannot rewind while the task runs"))?;
    let prompt = task.rewind(&mut agent, req.message, req.code, req.conversation).map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(json!({"prompt": prompt})))
}

#[derive(Deserialize)]
struct SetMode {
    mode: String,
}

async fn set_mode(State(state): State<Shared>, Path(id): Path<u64>, Json(req): Json<SetMode>) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let mode = crate::security::permissions::Mode::parse(&req.mode).map_err(bad_request)?;
    task.permissions.set_mode(mode);
    task.push(json!({"type": "permission_mode", "mode": mode.as_str()}));
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct NewTask {
    prompt: String,
    /// `main` (default) or a subagent type.
    agent: Option<String>,
    model: Option<String>,
    /// A reasoning effort for the session, as `/effort` does; absent or
    /// empty follows the configuration.
    effort: Option<String>,
    /// The subagent model for the session, as `/model`'s subagent tab does;
    /// absent or empty follows the configuration. A task dispatched to a
    /// subagent type carries no subagents, so it is ignored there.
    subagent_model: Option<String>,
    /// Images pasted into the prompt, resolving its `[Image #n]`
    /// placeholders; empty when the prompt carries none.
    #[serde(default)]
    images: Vec<PastedImage>,
    title: Option<String>,
    /// Run the task in a git worktree of its own.
    #[serde(default)]
    worktree: bool,
}

async fn create_task(State(state): State<Shared>, Json(req): Json<NewTask>) -> ApiResult<Json<Value>> {
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err(bad_request("the prompt is empty"));
    }
    let def = match req.agent.as_deref().map(str::trim).filter(|a| !a.is_empty() && *a != "main") {
        Some(name) => Some(
            state
                .agent_defs
                .iter()
                .find(|d| d.name == name)
                .cloned()
                .ok_or_else(|| bad_request(format!("unknown agent type {name}")))?,
        ),
        None => None,
    };
    let expanded;
    let prompt = if let Some(first) = def.as_ref().and_then(|d| d.profile.initial_prompt.as_deref()) {
        expanded = format!("{first}\n{prompt}");
        expanded.trim()
    } else { prompt };
    let files = FileTracker::default();
    let worktree = if req.worktree {
        let name = crate::session::new_id();
        let cwd = std::env::current_dir().map_err(|e| bad_request(format!("finding the working directory: {e}")))?;
        match tokio::task::spawn_blocking(move || crate::subagent::worktree::Worktree::create(&cwd, &name)).await {
            Ok(Ok(tree)) => Some(tree),
            Ok(Err(e)) => return Err(bad_request(format!("Could not make a git worktree: {e:#}"))),
            Err(e) => return Err(bad_request(format!("Could not make a git worktree: {e}"))),
        }
    } else {
        None
    };
    let agent = {
        let live = state.live.read().unwrap();
        let client = live.client()?;
        // The chosen model, else what the `agent` tool would use.
        let mut client = match (req.model.as_deref().map(str::trim).filter(|m| !m.is_empty()), &def, &live.model) {
            (Some(spec), _, _) => client.switch(spec),
            (None, Some(def), Ok((_, agent_tool))) => agent_tool.client_for(def),
            _ => Ok(client.clone()),
        }
        .map_err(|e| bad_request(format!("{e:#}")))?;
        if let Some(effort) = req.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            let effort = Effort::parse(effort).map_err(|e| bad_request(format!("{e:#}")))?;
            client.set_effort(Some(effort));
        }
        // A subagent type dispatch carries no subagents: only a main-agent
        // task has a subagent model to choose.
        if def.is_none()
            && let Some(model) = req.subagent_model.as_deref().map(str::trim).filter(|m| !m.is_empty())
        {
            client.set_subagent_model(Some(model)).map_err(|e| bad_request(format!("{e:#}")))?;
        }
        let tools = task_tools(&live, def.as_ref(), &files);
        let system = crate::tools::workdir::sync(worktree.as_ref().map(|tree| tree.workdir.clone()), || match &def {
            Some(def) => crate::prompt::as_main(def, &tools),
            None => crate::prompt::main(&tools),
        });
        if req.effort.as_deref().is_none_or(|s| s.trim().is_empty())
            && let Some(effort) = def.as_ref().and_then(|d| d.effort)
        {
            client.set_effort(Some(effort));
        }
        let mut agent = Agent::new(client, tools, system);
        if let Some(def) = &def { agent.set_profile(def); }
        agent.set_git_status(true);
        agent
    };
    let model = agent.client().spec().to_string();
    let multimodal = agent.client().multimodal();
    let (work, user) = user_message(&state, prompt, &files, &req.images, &model, multimodal).await?;
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let title = req.title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| title_for(prompt));
    let task = Task::new(id, title, def, files, agent, state.forks.clone(), worktree);
    state.tasks.lock().unwrap().insert(id, task.clone());
    task.start(work, user).map_err(bad_request)?;
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct NewMessage {
    prompt: String,
    /// Images pasted into the prompt, resolving its `[Image #n]`
    /// placeholders; empty when the prompt carries none.
    #[serde(default)]
    images: Vec<PastedImage>,
}

async fn send_message(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(req): Json<NewMessage>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err(bad_request("the prompt is empty"));
    }
    let (work, user) = match prompt.strip_prefix("/compact").filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        Some(focus) => {
            let focus = Some(focus.trim()).filter(|f| !f.is_empty()).map(String::from);
            (Work::Compact(focus), json!({"type": "user", "text": prompt, "attachments": [], "warnings": [], "images": []}))
        }
        None => {
            let client = task.current_client(state.live.read().unwrap().client()?);
            user_message(&state, prompt, &task.files, &req.images, client.spec(), client.multimodal()).await?
        }
    };
    task.send(work, user).map_err(|e| api_error(StatusCode::CONFLICT, e))?;
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct SwitchModel {
    model: String,
}

async fn switch_model(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(req): Json<SwitchModel>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let client = {
        // Resolve against the task's current provider, as `/model` does.
        task.current_client(state.live.read().unwrap().client()?)
    };
    let client = client.switch(&req.model).map_err(|e| bad_request(format!("{e:#}")))?;
    let mut agent =
        task.agent.try_lock().map_err(|_| api_error(StatusCode::CONFLICT, "cannot switch models while running"))?;
    task.set_client(&mut agent, client);
    drop(agent);
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct SetEffort {
    /// `low`, `medium`, `high`, `xhigh` or `max`; `null`, empty or `auto`
    /// restores the configured effort, as `/effort auto` does.
    effort: Option<String>,
}

/// Overrides the task's reasoning effort for the session, as the CLI's
/// `/effort` does; nothing is written to the settings file.
async fn set_task_effort(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(req): Json<SetEffort>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let effort = match req.effort.as_deref().map(str::trim).filter(|e| !e.is_empty() && *e != "auto" && *e != "default") {
        Some(level) => Some(Effort::parse(level).map_err(|e| bad_request(format!("{e:#}")))?),
        None => None,
    };
    let mut agent =
        task.agent.try_lock().map_err(|_| api_error(StatusCode::CONFLICT, "cannot change effort while running"))?;
    task.set_effort(&mut agent, effort);
    drop(agent);
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct SetSubagentModel {
    /// A `provider/model` spec; `null` or empty makes subagents follow the
    /// main model, as the CLI's `/model` subagent tab does.
    model: Option<String>,
}

/// Chooses the subagent model for the task's session, as the CLI's `/model`
/// does; nothing is written to the settings file.
async fn set_task_subagent_model(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(req): Json<SetSubagentModel>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let model = req.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let mut agent = task.agent.try_lock().map_err(|_| {
        api_error(StatusCode::CONFLICT, "cannot change the subagent model while running")
    })?;
    task.set_subagent_model(&mut agent, model).map_err(|e| bad_request(format!("{e:#}")))?;
    drop(agent);
    Ok(Json(task.summary()))
}

async fn cancel_task(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    if !task.cancel() {
        return Err(api_error(StatusCode::CONFLICT, "the task is not running"));
    }
    Ok(Json(task.summary()))
}

async fn delete_task(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    let task = state.tasks.lock().unwrap().remove(&id).ok_or_else(|| api_error(StatusCode::NOT_FOUND, "no such task"))?;
    task.cancel();
    // Open event streams may keep the task alive for a while; its subagents
    // stop now.
    task.subagents.reset();
    let session = task.session_id();
    // Once the cancelled turn lets go of the agent — after its last autosave —
    // the conversation goes with the task.
    tokio::spawn(async move {
        task.agent.lock().await.end_session("other").await;
        drop_session(session.as_deref());
    });
    Ok(Json(json!({"deleted": id})))
}

/// Removes a saved session's file and its checkpoints.
fn drop_session(id: Option<&str>) {
    let Some(id) = id else { return };
    if let Some(store) = crate::session::Store::default_location() {
        let _ = store.remove(id);
    }
    if let Some(dir) = crate::session::checkpoint::session_dir(id) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

async fn delete_session(State(state): State<Shared>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let store =
        crate::session::Store::default_location().ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let deleted = delete_session_from(&state, store, &id).await?;
    Ok(Json(json!({"deleted": deleted})))
}

/// Deletes the saved conversation `id` from `store`. A finished task that
/// still holds the conversation goes with it, so it cannot save the
/// conversation again; a task that is still running must be stopped or
/// deleted first.
async fn delete_session_from(state: &Shared, store: crate::session::Store, id: &str) -> ApiResult<String> {
    let (meta, _) = store.load(id).map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    let holders: Vec<Arc<Task>>;
    {
        let mut tasks = state.tasks.lock().unwrap();
        holders = tasks
            .values()
            .filter(|t| t.session_id().as_deref() == Some(meta.id.as_str()))
            .cloned()
            .collect();
        if holders.iter().any(|t| t.is_active()) {
            return Err(api_error(
                StatusCode::CONFLICT,
                "the session is in use by a running task; stop or delete that task first",
            ));
        }
        // Take the finished tasks out first, so nothing can start a turn
        // that saves the conversation while its file goes.
        for task in &holders {
            tasks.remove(&task.id);
        }
    }
    for task in holders {
        task.cancel();
        task.subagents.reset();
        task.agent.lock().await.end_session("other").await;
    }
    store.remove(&meta.id).map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    if let Some(dir) = crate::session::checkpoint::session_dir(&meta.id) {
        let _ = std::fs::remove_dir_all(dir);
    }
    Ok(meta.id)
}

#[derive(Deserialize)]
struct EventsQuery {
    /// Last sequence number already seen.
    after: Option<usize>,
}

/// Server-sent events: the task's log from the given point, then live
/// events. Each event's id is its sequence number, so a reconnecting
/// `EventSource` resumes where it left off (`Last-Event-ID`).
async fn task_events(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Query(query): Query<EventsQuery>,
    headers: HeaderMap,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let task = find_task(&state, id)?;
    let last_seen = headers
        .get("last-event-id")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<usize>().ok())
        .or(query.after);
    let from = last_seen.map_or(0, |n| n + 1);
    let (backlog, rx) = task.subscribe(from);
    drop(task);
    // A receiver that lags behind ends the stream; the browser reconnects
    // and replays the missed events from the log.
    let live = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.ok().map(|item| (item, rx))
    });
    // Only transcript viewers request thinking text. Other clients keep
    // their original event stream and can resume using the same event IDs.
    let thinking = headers.get("x-harness-thinking").is_some_and(|v| v == "1");
    let stream = futures::stream::iter(backlog)
        .chain(live)
        .filter(move |event| futures::future::ready(thinking || !event.thinking))
        .map(|event| {
            Ok(Event::default()
                .id(event.seq.to_string())
                .data(&*event.data))
        });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts() {
        for host in ["localhost:8787", "127.0.0.1:1", "[::1]:8787", "localhost", "app.localhost:80"] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in ["evil.com", "127.0.0.1.evil.com:80", "", "[::2]:1"] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    fn web_flag() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_flag(&args(&[])).unwrap(), None);
        assert_eq!(parse_flag(&args(&["fix it"])).unwrap(), None);
        assert_eq!(parse_flag(&args(&["--web"])).unwrap().as_deref(), Some(DEFAULT_ADDR));
        assert_eq!(parse_flag(&args(&["--web=0.0.0.0:9000"])).unwrap().as_deref(), Some("0.0.0.0:9000"));
        assert!(parse_flag(&args(&["--web", "hi"])).is_err());
    }

    #[test]
    fn masks_secrets() {
        assert_eq!(mask("short"), "••••");
        assert_eq!(mask("sk-ant-api03-abcdefgh"), "sk-a…efgh");
    }

    #[tokio::test]
    async fn deleting_a_session_removes_the_finished_task_holding_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::session::Store::new(dir.path().join("sessions"));
        let recorder = crate::session::Recorder::new(store.clone(), "/tmp".into());
        let messages = [crate::llm::Message::user(vec![json!({"type": "text", "text": "hi"})])];
        recorder.save(&messages, "mock/main").unwrap();
        let meta = recorder.meta();
        let (client, _) = crate::agent::mock::gateway(|_| (vec![], "end_turn", 1)).await;
        let agent = Agent::new(client, ToolRegistry::new(), "sys");
        let task = Task::resumed(1, FileTracker::default(), agent, Forks::default(), store.clone(), meta.clone());
        let state = Arc::new(AppState {
            base_tools: ToolRegistry::new(),
            skills: Arc::new(Vec::new()),
            agent_defs: Arc::new(Vec::new()),
            mcp: Value::Null,
            plugins: Value::Null,
            reporter: Arc::new(|_: &Value| {}),
            forks: Forks::default(),
            live: RwLock::new(Live { model: Err("no model in this test".into()), tools: ToolRegistry::new() }),
            tasks: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(1),
            token: "test".into(),
            loopback: true,
        });
        state.tasks.lock().unwrap().insert(1, task);

        // The finished task no longer holds the conversation once the
        // session is deleted, and the conversation's file is gone.
        assert_eq!(delete_session_from(&state, store.clone(), &meta.id).await.unwrap(), meta.id);
        assert!(state.tasks.lock().unwrap().is_empty());
        assert!(store.load(&meta.id).is_err());
    }

    #[test]
    fn titles() {
        assert_eq!(title_for("fix the bug\nmore"), "fix the bug");
        assert_eq!(title_for(&"字".repeat(70)).chars().count(), 61);
    }

    #[test]
    fn blocks_media_for_text_only_models() {
        use crate::llm::config::tests::{file, no_env};
        use crate::llm::Providers;
        let image = mentions::Attachment {
            label: "pic.png (image, 1 B)".into(),
            blocks: vec![json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}})],
        };
        let document = mentions::Attachment {
            label: "spec.pdf (pdf, 1 B)".into(),
            blocks: vec![json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "AA=="}})],
        };
        assert!(check_multimodal(&[], "gw/m", false).is_ok());
        assert!(check_multimodal(std::slice::from_ref(&image), "gw/m", true).is_ok());
        assert!(check_multimodal(std::slice::from_ref(&image), "gw/text-only", false).is_err());
        assert!(check_multimodal(std::slice::from_ref(&document), "gw/text-only", false).is_err());

        let providers = Providers::from_parts(
            &file(json!({"model": "gw/m", "providers": {"gw": {
                "protocol": "anthropic", "base_url": "https://gw.example.com", "api_key": "k",
                "models": {"m": {}, "text-only": {"multimodal": false}}
            }}})),
            &no_env,
        )
        .unwrap();
        let info = providers_json(&providers);
        assert_eq!(info["multimodal"]["gw/m"], true);
        assert_eq!(info["multimodal"]["gw/text-only"], false);
    }

    #[test]
    fn pasted_images_attach() {
        let images = vec![
            PastedImage { n: 1, media_type: "image/png".into(), data: BASE64.encode(b"hi") },
            PastedImage { n: 2, media_type: "image/png".into(), data: BASE64.encode(b"gone") },
        ];
        let out = pasted_attachments("look: [Image #1]", &images).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].label, "[Image #1] (image, 2 B)");
        assert_eq!(out[0].blocks[0]["text"].as_str(), Some("[Image #1]:"));
        assert_eq!(out[0].blocks[1]["source"]["data"].as_str(), Some(BASE64.encode(b"hi").as_str()));
        // The user event carries the same image for previews.
        let blocks: Vec<Value> = out.iter().flat_map(|a| a.blocks.clone()).collect();
        assert_eq!(tasks::media_blocks(blocks.iter()), vec![json!({
            "type": "image", "source": out[0].blocks[1]["source"], "title": null,
        })]);
        // An image whose placeholder the prompt dropped is not attached.
        assert!(pasted_attachments("nothing here", &images).unwrap().is_empty());
        // The API takes image types only, under its limit, base64 and all.
        let tiff = PastedImage { n: 1, media_type: "image/tiff".into(), data: "aGk=".into() };
        assert!(pasted_attachments("[Image #1]", &[tiff]).is_err());
        let huge = PastedImage { n: 1, media_type: "image/png".into(), data: BASE64.encode(vec![0u8; 4_000_000]) };
        assert!(pasted_attachments("[Image #1]", &[huge]).is_err());
        let broken = PastedImage { n: 1, media_type: "image/png".into(), data: "!!".into() };
        assert!(pasted_attachments("[Image #1]", &[broken]).is_err());
    }
}
