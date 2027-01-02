//! Desktop local API: the loopback HTTP/SSE server behind `harness --desktop`,
//! used by the desktop app (Electron) for configuring model gateways,
//! dispatching tasks to the main agent or a subagent type, and calling tools
//! directly.
//!
//! The API can run shell commands, so it is guarded: every API request needs
//! a token generated at startup, requests must come from the desktop app's
//! origin (`app://harness`), and state-changing requests must carry an
//! `X-Harness` header.

mod artifacts;
mod browser;
mod library;
pub(crate) use library::mcp_statuses;
use library::*;
mod history;
mod memory;
mod plugins;
mod runtime;
mod schedules;
mod sessions;
mod tasks;
mod workspace;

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
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::agent::Agent;
use crate::extensions::skills::Skill;
use crate::llm::config::{ModelConfig, ProviderConfig};
use crate::llm::{Client, Effort, Providers};
use crate::mentions;
use crate::settings::{self, Settings};
use crate::subagent::{AgentDef, AgentTool, Forks, MessageAgentTool, Reporter, StopAgentTool};
use crate::tools::{BrowserMode, FileTracker, ToolRegistry};

use tasks::{Task, Work};

// One workspace per desktop process. Keep the Electron parent informed even
// when no renderer is following the task (including scheduled runs).
static TASK_STATUS_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

// A killed Electron process cannot send SIGINT. Stop the orphan before it
// can race a reopened workspace writing the same conversation.
async fn parent_exited() {
    let Some(pid) = std::env::var("HARNESS_DESKTOP_PARENT_PID")
        .ok()
        .and_then(|value| value.parse::<libc::pid_t>().ok())
    else {
        return std::future::pending().await;
    };
    // SAFETY: getppid takes no pointers and has no preconditions.
    while unsafe { libc::getppid() } == pid {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// Builds the notification line for the Electron parent. The parent decides
/// whether the user is already looking at this session and shows the system
/// notification. Bodies are kept short; the renderer-facing text is further
/// reduced to its first line.
pub(super) fn desktop_notification(
    kind: &str,
    session_id: &str,
    title: &str,
    task: u64,
    turn: usize,
    question: Option<u64>,
    body: &str,
) -> Value {
    json!({
        "kind": kind,
        "session_id": session_id,
        "title": title,
        "task": task,
        "turn": turn,
        "question": question,
        "body": body.chars().take(500).collect::<String>(),
    })
}

/// Tells the Electron parent that a session needs the user's attention.
pub(super) fn notify_desktop(payload: Value) {
    let Some(pid) = std::env::var("HARNESS_DESKTOP_PARENT_PID")
        .ok()
        .and_then(|value| value.parse::<libc::pid_t>().ok())
    else {
        return;
    };
    // A stale variable inherited by a test or CLI process is not a desktop parent.
    // SAFETY: getppid takes no pointers and has no preconditions.
    if unsafe { libc::getppid() } != pid {
        return;
    }
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", json!({ "notification": payload }));
    let _ = out.flush();
}

async fn report_activity(state: &AppState) {
    use std::io::Write;

    // Sync the parent with work that already exists when the reporter starts;
    // the desktop side defaults to inactive and would otherwise miss it.
    let busy = || {
        state
            .tasks
            .lock()
            .unwrap()
            .values()
            .any(|t| t.needs_power())
    };
    let mut active = busy();
    if active && writeln!(std::io::stdout(), "{}", json!({"active": active})).is_err() {
        return;
    }
    loop {
        // Register before reading state so a change between the read and the
        // await is not missed.
        let changed = TASK_STATUS_CHANGED.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        // Keep the assertion across a child finishing and its orchestrator
        // consuming the result. Recheck before sending an idle transition.
        if active && !busy() {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        }
        let next = busy();
        if next != active {
            active = next;
            if writeln!(std::io::stdout(), "{}", json!({"active": active})).is_err() {
                break;
            }
        }
        // Detached work may finish without another parent status transition.
        if active {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), changed).await;
        } else {
            changed.await;
        }
    }
}

/// Everything the server needs from startup.
pub struct Setup {
    pub desktop_config: settings::Desktop,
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
    pub desktop_mcp: crate::extensions::mcp::Servers,
    pub disabled_skills: Arc<Vec<Skill>>,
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
            bad_request(format!(
                "no usable model: {e}; configure one on the Models page"
            ))
        })
    }
}

struct AppState {
    desktop_config: settings::Desktop,
    /// The reloadable extension snapshot: base tools, skills, subagent
    /// definitions, MCP status and plugin load status. Replaced atomically
    /// by `/api/extensions/reload`; new tasks and later tool builds use the
    /// current snapshot.
    extensions: RwLock<Arc<ExtensionState>>,
    reload_lock: tokio::sync::Mutex<()>,
    reporter: Reporter,
    forks: Forks,
    live: RwLock<Live>,
    tasks: Mutex<BTreeMap<u64, Arc<Task>>>,
    session_changes: tokio::sync::Mutex<()>,
    next_id: AtomicU64,
    token: String,
    workspace: Option<Arc<workspace::Workspace>>,
    store: Option<crate::session::Store>,
    history: Option<Arc<history::History>>,
    schedules: Option<Arc<schedules::Store>>,
}

/// The parts of the extensions that can be reloaded at runtime.
struct ExtensionState {
    active: Option<settings::Desktop>,
    desktop_mcp: crate::extensions::mcp::Servers,
    disabled_skills: Arc<Vec<Skill>>,
    base_tools: ToolRegistry,
    skills: Arc<Vec<Skill>>,
    agent_defs: Arc<Vec<AgentDef>>,
    /// MCP server statuses, as shown in the UI.
    mcp: Value,
    /// The enabled plugins, as shown in the UI.
    plugins: Value,
}

type Shared = Arc<AppState>;

impl AppState {
    /// The current extension snapshot.
    fn extensions(&self) -> Arc<ExtensionState> {
        self.extensions.read().unwrap().clone()
    }

    /// The currently loaded record of plugin `id`, if it was loaded at
    /// startup with the active policy.
    pub(super) fn loaded_plugin(&self, id: &str) -> Option<Value> {
        self.extensions()
            .plugins
            .as_array()?
            .iter()
            .find(|p| p["id"] == id)
            .cloned()
    }
}

/// Runs the desktop local API server on `addr` (normally an ephemeral
/// loopback port, `127.0.0.1:0`).
pub async fn serve(addr: &str, mut setup: Setup) -> Result<()> {
    let addr: SocketAddr = tokio::net::lookup_host(addr)
        .await
        .with_context(|| format!("resolving {addr}"))?
        .next()
        .ok_or_else(|| anyhow!("{addr} resolves to no address"))?;
    let token = crate::util::random_token();
    let store = {
        let path = crate::util::harness_home()
            .context("missing home directory")?
            .join("data.db");
        Some(crate::storage::open(
            &path,
            std::env::current_dir()?.display().to_string(),
        )?)
    };

    if let Some(recovery) = store.as_ref().and_then(|store| store.runtime()) {
        recovery.startup().await?;
    }
    let _ = tokio::task::spawn_blocking(crate::subagent::worktree::sweep_abandoned).await;
    let home = Some(crate::util::harness_home().context("missing home directory")?);
    let workspace = {
        let ws = workspace::Workspace::open(home.as_deref().context("missing home directory")?)?;
        setup.tools.set_documents(ws.documents.clone());
        setup.tools.register(artifacts::Publish(ws.archive.clone()));
        setup.tools.register(browser::Browser(ws.browser.clone()));
        Some(ws)
    };
    if let Some((ws, home)) = workspace.as_ref().zip(home.as_deref())
        && let Err(e) = memory::import(home, &ws.files.id)
    {
        eprintln!("earlier memories not imported: {e:#}");
    }
    setup.tools.renew_code();
    let schedules = workspace
        .as_ref()
        .zip(home.as_deref())
        .map(|(ws, home)| schedules::Store::open(home, ws.files.id.clone()).map(Arc::new))
        .transpose()?;
    let extensions = Arc::new(ExtensionState {
        base_tools: setup.tools,
        skills: setup.skills,
        agent_defs: setup.agent_defs,
        mcp: setup.mcp,
        active: Some(setup.desktop_config),
        desktop_mcp: setup.desktop_mcp,
        disabled_skills: setup.disabled_skills,
        plugins: setup.plugins,
    });
    let live = build_live(
        &extensions,
        &setup.reporter,
        &setup.forks,
        setup
            .providers
            .and_then(Client::new)
            .map_err(|e| format!("{e:#}")),
    );
    if let Err(e) = &live.model {
        eprintln!("\x1b[33mno usable model yet ({e}); configure one in the desktop app\x1b[0m");
    }
    let state = Arc::new(AppState {
        desktop_config: setup.desktop_config,
        extensions: RwLock::new(extensions),
        reload_lock: Default::default(),
        reporter: setup.reporter,
        forks: setup.forks,
        live: RwLock::new(live),
        tasks: Mutex::new(BTreeMap::new()),
        session_changes: tokio::sync::Mutex::new(()),
        next_id: AtomicU64::new(1),
        token,
        workspace,
        store,
        history: Some(history::History::open(home.as_deref().unwrap())?),
        schedules,
    });

    let app = Router::new()
        .merge(workspace::routes(state.workspace.as_ref()))
        .merge(memory::routes())
        .merge(history::routes())
        .merge(schedules::routes())
        .route("/api/info", get(info))
        .route("/api/extensions", get(get_extensions).put(save_extensions))
        .route("/api/extensions/reload", post(reload_extensions))
        .route("/api/extensions/switch", post(switch_extension))
        .route("/api/extensions/skills", post(add_skill))
        .route(
            "/api/mcp-servers",
            get(list_mcp_servers).put(save_mcp_server),
        )
        .route("/api/mcp-servers/import", post(import_mcp_servers))
        .route("/api/mcp-servers/{name}", delete(delete_mcp_server))
        .route(
            "/api/providers",
            post(save_provider)
                .put(save_provider)
                .delete(delete_provider),
        )
        .route("/api/providers/enabled", post(set_provider_enabled))
        .route("/api/providers/models", post(list_provider_models))
        .route("/api/providers/reload", post(reload_providers))
        .route(
            "/api/models",
            post(add_model).put(update_model).delete(delete_model),
        )
        .route("/api/models/default", post(default_model))
        .route("/api/models/title", post(title_model))
        .route("/api/models/advisor", post(advisor_model))
        .route("/api/config", post(save_config))
        .route("/api/deepseek", post(save_deepseek))
        .route("/api/tools", get(list_tools))
        .route("/api/tools/{name}", post(call_tool))
        .route("/api/runtime/resources", get(runtime_resources))
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/{id}", get(get_task).delete(delete_task))
        .route("/api/tasks/{id}/messages", post(send_message))
        .route(
            "/api/tasks/{id}/messages/{message}/withdraw",
            post(withdraw_message),
        )
        .route("/api/tasks/{id}/model", post(switch_model))
        .route("/api/tasks/{id}/effort", post(set_task_effort))
        .route(
            "/api/tasks/{id}/subagent-model",
            post(set_task_subagent_model),
        )
        .route("/api/tasks/{id}/cancel", post(cancel_task))
        .route(
            "/api/tasks/{id}/processes/{shell_id}/stop",
            post(stop_process),
        )
        .route("/api/tasks/{id}/fork", post(fork_task))
        .route("/api/tasks/{id}/events", get(task_events))
        .route("/api/tasks/{id}/runtime", get(runtime::snapshot))
        .route("/api/tasks/{id}/runtime/metrics", get(runtime::metrics))
        .route("/api/tasks/{id}/runtime/events", get(runtime::events))
        .route("/api/tasks/{id}/runtime/wait", post(runtime::wait))
        .route("/api/tasks/{id}/runtime/recover", post(runtime::recover))
        .route(
            "/api/tasks/{id}/runtime/{task}/output",
            get(runtime::output),
        )
        .route(
            "/api/tasks/{id}/runtime/{task}/cancel",
            post(runtime::cancel),
        )
        .route("/api/tasks/{id}/subagents", get(list_subagents))
        .route("/api/tasks/{id}/subagents/{agent_id}", get(get_subagent))
        .route(
            "/api/tasks/{id}/subagents/{agent_id}/stop",
            post(stop_subagent),
        )
        .route("/api/tasks/{id}/permissions", get(get_permissions))
        .route(
            "/api/tasks/{id}/permissions/{question}",
            post(answer_permission),
        )
        .route(
            "/api/tasks/{id}/questions/{question}",
            post(answer_question),
        )
        .route("/api/tasks/{id}/checkpoints", get(list_checkpoints))
        .route("/api/tasks/{id}/rewind", post(rewind_task))
        .route("/api/sessions", get(list_sessions))
        .route("/api/sessions/all", get(list_every_session))
        .route("/api/sessions/projects", get(list_session_projects))
        .route("/api/sessions/overview", get(sessions::overview))
        .route("/api/sessions/{id}", delete(delete_session))
        .route("/api/sessions/{id}/archive", post(archive_session))
        .route("/api/sessions/{id}/resume", post(resume_session))
        .route("/api/sessions/{id}/fork", post(fork_session))
        .route("/api/sessions/{id}/project", post(set_session_project))
        .route("/api/sessions/{id}/title", post(set_session_title))
        .route("/api/sessions/{id}/auto-title", post(auto_session_title))
        .route("/api/sessions/{id}/trajectory", get(sessions::trajectory))
        .route(
            "/api/sessions/{id}/trajectory/export",
            get(sessions::trajectory_export),
        )
        .route("/api/tasks/{id}/mode", post(set_mode))
        .route("/api/chrome", post(chrome_status))
        .route("/api/tasks/{id}/browser", post(set_browser))
        .route(
            "/api/plugins",
            get(plugins::list_plugins).with_state(state.clone()),
        )
        .route("/api/plugins/marketplaces", get(plugins::list_marketplaces))
        .route("/api/plugins/available", get(plugins::list_available))
        .route("/api/plugins/details", get(plugins::plugin_details))
        .route("/api/plugins/install", post(plugins::install_plugin))
        .route("/api/plugins/uninstall", post(plugins::uninstall_plugin))
        .route("/api/plugins/enable", post(plugins::set_plugin_enabled))
        .route("/api/plugins/disable", post(plugins::set_plugin_enabled))
        .route("/api/plugins/configure", post(plugins::configure_plugin))
        .route("/api/plugins/update", post(plugins::update_plugins))
        .route(
            "/api/plugins/marketplaces/add",
            post(plugins::add_marketplace),
        )
        .route(
            "/api/plugins/marketplaces/remove",
            post(plugins::remove_marketplace),
        )
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    let addr = listener.local_addr()?;
    let schedule_worker = state
        .schedules
        .as_ref()
        .map(|_| tokio::spawn(schedules::run(Arc::downgrade(&state))));
    println!(
        "{}",
        json!({"url":format!("http://{addr}"),"token":state.token,"workspace_id":state.workspace.as_ref().map(|ws|&ws.files.id)})
    );
    // Open event streams never finish, so stop without waiting for them.
    tokio::select! {
        result = axum::serve(listener, app) => result.context("web server failed")?,
        _ = report_activity(&state) => {}
        _ = parent_exited() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    if let Some(worker) = schedule_worker {
        worker.abort();
    }
    let tasks: Vec<_> = state.tasks.lock().unwrap().values().cloned().collect();
    for task in &tasks {
        task.interrupt_for_shutdown();
    }
    for task in &tasks {
        task.save_cancelled().await;
    }
    let drain = futures::future::join_all(tasks.iter().map(|task| task.shells.drain()));
    if tokio::time::timeout(std::time::Duration::from_secs(3), drain)
        .await
        .is_err()
    {
        eprintln!("timed out draining background commands during shutdown");
    }
    if let Some(recovery) = state.store.as_ref().and_then(|store| store.runtime()) {
        recovery.flush().await?;
    }
    Ok(())
}

fn build_live(
    extensions: &ExtensionState,
    reporter: &Reporter,
    forks: &Forks,
    client: Result<Client, String>,
) -> Live {
    let mut tools = extensions.base_tools.clone();
    let model = client.map(|client| {
        let agent_tool = Arc::new(AgentTool::new(
            extensions.agent_defs.clone(),
            extensions.base_tools.clone(),
            client.clone(),
            reporter.clone(),
        ));
        register_subagent_stack(&mut tools, &agent_tool, forks);
        tools.renew_code();
        (client, agent_tool)
    });
    Live { model, tools }
}

use crate::subagent::worktree::Worktree;

fn coordinator_tools(tools: &mut ToolRegistry) {
    tools.retain(|tool| {
        let name = tool.name();
        sessions::TOOLS.contains(&name)
            || history::NAMES.contains(&name)
            || matches!(
                name,
                harness_core::memory::READ
                    | harness_core::memory::SAVE
                    | harness_core::memory::DELETE
            )
            || matches!(
                name,
                "ask_user_question" | "advisor" | "read" | "glob" | "grep" | "tool_search"
            )
    });
}

fn refresh_task_tools(state: &Shared, task: &Task, agent: &mut Agent) {
    let mut tools = task_tools_with_browser(
        state,
        agent.client(),
        task.def.as_ref(),
        &task.files,
        &task.forks,
        Browsers::session(),
        &task.session_scope,
    );
    if task.orchestrator {
        coordinator_tools(&mut tools);
    }
    agent.set_tools(tools);
}

/// Do not replace tools in the middle of a turn. A busy task picks up
/// the latest library as soon as its agent lock becomes available.
fn refresh_tasks(state: &Shared, client: Option<&Client>) -> (usize, usize) {
    let tasks: Vec<_> = state.tasks.lock().unwrap().values().cloned().collect();
    let count = tasks.len();
    let mut refreshed = 0;
    for task in tasks {
        if let Ok(mut agent) = task.agent.try_lock() {
            task.ensure_loaded(&mut agent);
            if let Some(client) = client {
                task.set_client(&mut agent, task.current_client(client));
            }
            refresh_task_tools(state, &task, &mut agent);
            refreshed += 1;
        } else {
            let reload_client = client.is_some();
            let weak = Arc::downgrade(state);
            let task = task.clone();
            tokio::spawn(async move {
                let mut agent = task.agent.lock().await;
                task.ensure_loaded(&mut agent);
                if let Some(state) = weak.upgrade() {
                    // Multiple edits may have happened during this turn.
                    let _guard = state.reload_lock.lock().await;
                    if reload_client && let Ok(client) = state.live.read().unwrap().client() {
                        task.set_client(&mut agent, task.current_client(client));
                    }
                    refresh_task_tools(&state, &task, &mut agent);
                }
            });
        }
    }
    (refreshed, count - refreshed)
}

/// A session preference never excludes the other browser. Only an explicit
/// per-message directive restricts the tools for one turn.
struct Browsers {
    builtin: bool,
    chrome: bool,
}

impl Browsers {
    fn session() -> Self {
        Self {
            builtin: true,
            chrome: crate::chrome::enabled() && crate::chrome::installed(),
        }
    }
}

fn validate_preference(tools: &ToolRegistry, preference: BrowserMode) -> ApiResult<()> {
    match preference {
        BrowserMode::Chrome if !tools.names().any(crate::chrome::tools::is_tool) => {
            Err(bad_request(
                "Chrome is unavailable for automatic use. Check the extension and settings or use /chrome with a request.",
            ))
        }
        BrowserMode::Builtin if tools.get("browser").is_none() => Err(bad_request(
            "The built-in browser is unavailable for this task",
        )),
        _ => Ok(()),
    }
}

fn browser_preference(system: &mut String, preference: BrowserMode) {
    let browser = match preference {
        BrowserMode::Auto => return,
        BrowserMode::Chrome => "Chrome",
        BrowserMode::Builtin => "the built-in browser",
    };
    system.push_str(&format!(
        "\nWhen both browsers fit equally well, prefer {browser} unless the user specifies otherwise.\n"
    ));
}

/// The system prompt for a task's agent: the worktree-synced main prompt,
/// and the task's browser preference.
fn base_system_prompt(
    def: Option<&AgentDef>,
    tools: &ToolRegistry,
    worktree: Option<&Worktree>,
    browser: BrowserMode,
) -> String {
    let mut system =
        harness_workspace::workdir::sync(worktree.map(|tree| tree.workdir.clone()), || match def {
            Some(def) => crate::prompt::as_main(def, tools),
            None => crate::prompt::main(tools),
        });
    browser_preference(&mut system, browser);
    system
}

/// The tool set for a task's agent: a subagent type's own set, or every
/// tool; the file tools share the task's own file tracker.
fn task_tools_with_browser(
    state: &Shared,
    client: &Client,
    def: Option<&AgentDef>,
    files: &FileTracker,
    forks: &Forks,
    browsers: Browsers,
    scope: &Arc<sessions::Scope>,
) -> ToolRegistry {
    let extensions = state.extensions();
    let mut base = extensions.base_tools.clone();
    base.retain(|tool| tool.name() != "browser" && !crate::chrome::tools::is_tool(tool.name()));
    if browsers.builtin
        && let Some(workspace) = &state.workspace
    {
        base.register(browser::Browser(workspace.browser.clone()));
    }
    if browsers.chrome {
        crate::chrome::tools::register(&mut base);
    }
    if base.get("skill").is_some() {
        base.register(crate::extensions::skills::SkillTool::new(
            &extensions.skills,
            forks.clone(),
        ));
    }
    base.track_files(files);
    let agent_tool = Arc::new(AgentTool::new(
        extensions.agent_defs.clone(),
        base.clone(),
        client.clone(),
        state.reporter.clone(),
    ));
    let mut tools = if let Some(def) = def {
        agent_tool.registry_for(def)
    } else {
        base
    };
    if def.is_none() && subagents_enabled(state) {
        register_subagent_stack(&mut tools, &agent_tool, forks);
        sessions::register(&mut tools, state, scope);
    }
    if def.is_none() {
        harness_core::memory::register(&mut tools);
        history::register(&mut tools, state, scope);
    }
    tools.track_files(files);
    tools.renew_code();
    tools
}

/// Whether the desktop lets subagents run at all.
fn subagents_enabled(state: &AppState) -> bool {
    state.desktop_config.subagents
}

/// Registers the `agent` tool and the tools that drive subagents.
fn register_subagent_stack(tools: &mut ToolRegistry, agent_tool: &Arc<AgentTool>, forks: &Forks) {
    forks.set(agent_tool);
    tools.register_arc(agent_tool.clone());
    tools.register(MessageAgentTool(agent_tool.clone()));
    tools.register(StopAgentTool);
    tools.register(crate::tools::fork::ForkSessionTool);
}

/// Whether the model's commands run without the desktop's asking: once the
/// user turned on full access.
fn full_access(state: &AppState) -> bool {
    state.desktop_config.full_access
}

// ---------------------------------------------------------------------------
// Request guard

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(state): State<Shared>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if headers.get(header::ORIGIN) != Some(&header::HeaderValue::from_static("app://harness")) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    if req.uri().path().starts_with("/api/") {
        let given = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .unwrap_or("");
        if !constant_time_eq(given.as_bytes(), state.token.as_bytes()) {
            return api_error(StatusCode::UNAUTHORIZED, "missing or wrong token").into_response();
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
    state
        .tasks
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "no such task"))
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

/// The per-model overrides the settings file holds, without the inherited
/// defaults, so the editor can show what is configured and what is left empty.
fn model_settings_json(config: &ModelConfig) -> Value {
    let mut settings = Map::new();
    if let Some(value) = config.context_window {
        settings.insert("context_window".into(), json!(value));
    }
    if let Some(value) = config.max_tokens {
        settings.insert("max_tokens".into(), json!(value));
    }
    if let Some(value) = config.effort {
        settings.insert("effort".into(), json!(value.as_str()));
    }
    if let Some(value) = config.thinking {
        settings.insert("thinking".into(), json!(value));
    }
    if let Some(value) = config.multimodal {
        settings.insert("multimodal".into(), json!(value));
    }
    Value::Object(settings)
}

fn provider_entry(name: &str, p: &ProviderConfig) -> Value {
    let model_settings: Map<String, Value> = p
        .models
        .iter()
        .map(|(model, config)| (model.clone(), model_settings_json(config)))
        .collect();
    json!({
        "name": name,
        "protocol": p.protocol.as_str(),
        "base_url": p.base_url,
        "api_key": p.api_key.as_deref().map(mask),
        "enabled": p.enabled,
        "models": p.models.keys().collect::<Vec<_>>(),
        "model_settings": model_settings,
    })
}

fn configured_providers_json(settings: &Settings) -> Vec<Value> {
    let configured = Providers::configured(settings);
    configured
        .iter()
        .map(|(name, p)| {
            let mut entry = provider_entry(name, p);
            // An implicit provider's key comes from the environment; never
            // treat it as a configured entry the user can delete or rename.
            entry["implicit"] = json!(!settings.providers.contains_key(name));
            if let Some(raw) = settings.providers.get(name) {
                use crate::llm::config::AuthStyle;
                entry["header_names"] = json!(raw.headers.keys().collect::<Vec<_>>());
                entry["has_api_key"] = json!(raw.api_key.is_some());
                entry["auth"] = json!(raw.auth.map(|style| match style {
                    AuthStyle::XApiKey => "x-api-key",
                    AuthStyle::Bearer => "bearer",
                }));
            }
            entry
        })
        .collect()
}

fn providers_json(providers: &Providers) -> Value {
    let list: Vec<Value> = providers
        .names()
        .into_iter()
        .filter_map(|name| {
            let p = providers.provider(name)?;
            Some(provider_entry(name, p))
        })
        .collect();
    let mut multimodal = Map::new();
    let mut model_details = Map::new();
    let mut record = |spec: &str| {
        if let Ok(target) = providers.target(spec) {
            multimodal.insert(spec.to_string(), json!(target.multimodal()));
            model_details.insert(
                spec.to_string(),
                json!({
                    "context_window": target.context_window(),
                    "max_tokens": target.max_tokens(),
                    "effort": target.effort.as_str(),
                    "multimodal": target.multimodal(),
                    "thinking": target.thinking(),
                }),
            );
        }
    };
    for name in providers.names() {
        if let Some(p) = providers.provider(name).filter(|p| p.enabled) {
            for model in p.models.keys() {
                record(&format!("{name}/{model}"));
            }
        }
    }
    for spec in [
        Some(&providers.default_model),
        providers.subagent_model.as_ref(),
        providers.advisor_model.as_ref(),
        providers.title_model.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        record(spec);
    }
    json!({
        "default_model": providers.default_model,
        "subagent_model": providers.subagent_model,
        "advisor_model": providers.advisor_model,
        "title_model": providers.title_model,
        "effort": providers.effort.as_str(),
        "providers": list,
        "models": providers.listed_models(),
        "multimodal": multimodal,
        "model_details": model_details,
    })
}

async fn info(State(state): State<Shared>) -> Json<Value> {
    let path = settings::path();
    let live = state.live.read().unwrap();
    let extensions = state.extensions();
    let agents: Vec<Value> = extensions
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
    let skills: Vec<Value> = extensions
        .skills
        .iter()
        .map(|s| (s, false))
        .chain(extensions.disabled_skills.iter().map(|s| (s, true)))
        .map(|(s, disabled)| {
            let fork = s.fork.as_ref();
            let agent = fork.and_then(|f| f.agent.clone());
            let agent_available = agent
                .as_deref()
                .is_none_or(|name| extensions.agent_defs.iter().any(|d| d.name == name));
            let mut value = json!({
                "name": s.name,
                "description": s.description,
                "dir": s.dir.display().to_string(),
                "plugin": s.plugin.is_some(),
                "user_invocable": s.user_invocable,
                "model_invocable": s.model_invocable,
                "disabled": disabled,
                "agent": agent,
                "agent_available": agent_available,
                "requires_subagents": fork.is_some(),
            });
            if !agent_available {
                value["unavailable"] = json!("agent not loaded");
            } else if fork.is_some() && !subagents_enabled(&state) {
                value["unavailable"] = json!("subagents disabled");
            }
            value
        })
        .collect();
    let full_access = full_access(&state);
    let configured = Settings::load()
        .map(|settings| configured_providers_json(&settings))
        .unwrap_or_default();
    Json(json!({
        "cwd": std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
        "workspace_id": state.workspace.as_ref().map(|ws| &ws.files.id),
        "config": {
            "path": path.map(|p| std::path::absolute(p).unwrap_or(p.into()).display().to_string()),
            "error": live.model.as_ref().err(),
            "providers": configured,
            "active": live.model.as_ref().ok().map(|(c, _)| providers_json(c.providers())),
            // The DeepSeek web tools' key, on its own from the providers'.
            "deepseek": crate::tools::deepseek::active().map(|(source, key)| json!({"source": source, "api_key": mask(&key)})),
        },
        "agents": agents,
        "skills": skills.iter().filter(|s| s["user_invocable"] == true && s["disabled"] == false).collect::<Vec<_>>(),
        "skill_library": skills,
        "mcp": extensions.mcp,
        "plugins": extensions.plugins,
        "runtime": {
            "kind": "local",
            "label": if full_access {
                "本机执行 · 完全访问"
            } else {
                "本机执行 · 命令需确认"
            },
            "full_access": full_access,
            "sandbox": crate::security::sandbox::active().is_some(),
            "sandbox_status": crate::security::sandbox::status(),
            "ssh_targets": crate::tools::ssh::statuses(),
        },
    }))
}

#[derive(Deserialize)]
struct SaveDeepSeek {
    api_key: String,
}

/// Saves or clears the DeepSeek web tools' API key in the settings file's
/// own `deepseek` section and applies it to the running server.
async fn save_deepseek(
    State(state): State<Shared>,
    Json(req): Json<SaveDeepSeek>,
) -> ApiResult<Json<Value>> {
    let key = req.api_key.trim().to_owned();
    let edited = settings::edit(|root| {
        if key.is_empty() {
            root.remove("deepseek");
        } else {
            settings::object(root, "deepseek").insert("api_key".into(), json!(key));
        }
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

#[derive(Deserialize)]
struct SaveConfig {
    text: String,
}

/// Validates the edited settings file with the environment, saves it and
/// switches to the new providers. MCP servers and the sandbox are set up at
/// startup, so changes to those apply on the next start.
async fn save_config(
    State(state): State<Shared>,
    Json(req): Json<SaveConfig>,
) -> ApiResult<Json<Value>> {
    let path = settings::path().ok_or_else(|| bad_request("no settings file: HOME is not set"))?;
    let settings = Settings::parse(&req.text).map_err(|e| bad_request(format!("{e:#}")))?;
    let providers =
        Providers::from_settings(&settings).map_err(|e| bad_request(format!("{e:#}")))?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .map_err(|e| bad_request(format!("creating {}: {e}", dir.display())))?;
    }
    settings::write_private(path, &req.text)
        .map_err(|e| bad_request(format!("writing {}: {e}", path.display())))?;
    apply_client(
        state,
        settings,
        Client::new(providers).map_err(|e| format!("{e:#}")),
    )
    .await
}

fn valid_config_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn configured_provider<'a>(
    root: &'a mut Map<String, Value>,
    name: &str,
) -> Result<&'a mut Map<String, Value>> {
    root.get_mut("providers")
        .and_then(Value::as_object_mut)
        .and_then(|entries| entries.get_mut(name))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("unknown configured provider `{name}`"))
}

#[derive(Deserialize)]
struct ProviderEnabled {
    provider: String,
    enabled: bool,
}

/// Enables or disables one configured provider, keeping its settings and
/// models. Disabled providers stay in the settings but are not offered by
/// `/model` or resolved for requests. If this leaves no usable provider,
/// the change is still saved and the server stays up so the provider can be
/// enabled again from the UI.
async fn set_provider_enabled(
    State(state): State<Shared>,
    Json(req): Json<ProviderEnabled>,
) -> ApiResult<Json<Value>> {
    let name = req.provider.trim();
    if !valid_config_name(name) {
        return Err(bad_request("invalid provider name"));
    }
    let edited = settings::edit(|root| {
        let provider = configured_provider(root, name)?;
        if req.enabled {
            provider.remove("enabled");
        } else {
            provider.insert("enabled".into(), json!(false));
        }
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

/// POST creates a gateway. PUT only edits an existing local entry.
async fn save_provider(
    State(state): State<Shared>,
    method: Method,
    Json(req): Json<crate::llm::manage::ProviderEdit>,
) -> ApiResult<Json<Value>> {
    let name = req.name.trim();
    if !valid_config_name(name) {
        return Err(bad_request("invalid provider name"));
    }
    let edited = settings::edit(|root| {
        let provider = if method == Method::PUT {
            configured_provider(root, name)?
        } else {
            let entries = settings::object(root, "providers");
            if entries.contains_key(name) {
                bail!("服务名称已存在，请直接编辑该服务。");
            }
            settings::object(entries, name)
        };
        req.apply(provider)?;
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

#[derive(Deserialize)]
struct AddModel {
    provider: String,
    model: String,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
    effort: Option<String>,
    thinking: Option<bool>,
    multimodal: Option<bool>,
}

fn valid_model_name(model: &str) -> bool {
    !model.is_empty() && model.len() <= 512 && !model.chars().any(char::is_control)
}

/// Add a listed model while retaining the provider's credentials and overrides.
async fn add_model(
    State(state): State<Shared>,
    Json(req): Json<AddModel>,
) -> ApiResult<Json<Value>> {
    let name = req.provider.trim();
    let model = req.model.trim();
    if !valid_config_name(name) || !valid_model_name(model) {
        return Err(bad_request("invalid provider name or model"));
    }
    let edited = settings::edit(|root| {
        let provider = configured_provider(root, name)?;
        let models = provider
            .entry("models")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| anyhow!("provider models must be an object"))?;
        if models.contains_key(model) {
            bail!("model already exists");
        }
        let mut config = Map::new();
        if let Some(value) = req.context_window.filter(|n| *n > 0) {
            config.insert("context_window".into(), json!(value));
        }
        if let Some(value) = req.max_tokens.filter(|n| *n > 0) {
            config.insert("max_tokens".into(), json!(value));
        }
        if let Some(value) = req.effort.as_deref() {
            let effort = Effort::parse(value).map_err(|e| anyhow!("{e}"))?;
            config.insert("effort".into(), json!(effort.as_str()));
        }
        if let Some(value) = req.thinking {
            config.insert("thinking".into(), json!(value));
        }
        if let Some(value) = req.multimodal {
            config.insert("multimodal".into(), json!(value));
        }
        models.insert(model.to_owned(), Value::Object(config));
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

#[derive(Deserialize)]
struct UpdateModel {
    provider: String,
    model: String,
    #[serde(default)]
    settings: Map<String, Value>,
}

/// Applies one editable model setting; `null` removes the override so the
/// model falls back to the provider's or global default.
fn apply_model_setting(config: &mut Map<String, Value>, key: &str, value: &Value) -> Result<()> {
    match key {
        "context_window" | "max_tokens" | "effort" | "thinking" | "multimodal" => {}
        _ => bail!("未知的模型设置 `{key}`"),
    }
    if value.is_null() {
        config.shift_remove(key);
        return Ok(());
    }
    match key {
        "context_window" | "max_tokens" => {
            let tokens = value
                .as_u64()
                .filter(|n| *n > 0 && *n <= u64::from(u32::MAX))
                .ok_or_else(|| anyhow!("{key} 必须是正整数"))?;
            config.insert(key.to_owned(), json!(tokens));
        }
        "effort" => {
            let text = value
                .as_str()
                .ok_or_else(|| anyhow!("effort 必须是字符串"))?;
            let effort = Effort::parse(text).map_err(|e| anyhow!("{e}"))?;
            config.insert(key.to_owned(), json!(effort.as_str()));
        }
        "thinking" | "multimodal" => {
            let flag = value
                .as_bool()
                .ok_or_else(|| anyhow!("{key} 必须是布尔值"))?;
            config.insert(key.to_owned(), json!(flag));
        }
        _ => bail!("未知的模型设置 `{key}`"),
    }
    Ok(())
}

/// Change the settings of a listed model while keeping its credentials,
/// overrides and everything else on the provider.
async fn update_model(
    State(state): State<Shared>,
    Json(req): Json<UpdateModel>,
) -> ApiResult<Json<Value>> {
    let name = req.provider.trim();
    let model = req.model.trim();
    if !valid_config_name(name) || !valid_model_name(model) {
        return Err(bad_request("invalid provider name or model"));
    }
    let edited = settings::edit(|root| {
        let provider = configured_provider(root, name)?;
        let config = provider
            .get_mut("models")
            .and_then(Value::as_object_mut)
            .and_then(|models| models.get_mut(model))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| anyhow!("model `{name}/{model}` is not listed"))?;
        for (key, value) in &req.settings {
            apply_model_setting(config, key, value)?;
        }
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

#[derive(Deserialize)]
struct DeleteModel {
    provider: String,
    model: String,
}

async fn delete_model(
    State(state): State<Shared>,
    Json(req): Json<DeleteModel>,
) -> ApiResult<Json<Value>> {
    let name = req.provider.trim();
    let model = req.model.trim();
    if !valid_config_name(name) || !valid_model_name(model) {
        return Err(bad_request("invalid provider or model"));
    }
    let edited = settings::edit(|root| {
        let spec = format!("{name}/{model}");
        if root.get("model").and_then(Value::as_str) == Some(&spec) {
            bail!("cannot delete the default model; choose another default first");
        }
        let provider = configured_provider(root, name)?;
        let models = provider
            .get_mut("models")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| anyhow!("provider `{name}` has no listed models"))?;
        if models.remove(model).is_none() {
            bail!("model `{spec}` is not listed");
        }
        if models.is_empty() {
            provider.remove("models");
        }
        for key in ["subagent_model", "advisor_model", "title_model"] {
            if root.get(key).and_then(Value::as_str) == Some(&spec) {
                root.remove(key);
            }
        }
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

#[derive(Deserialize)]
struct ProviderRequest {
    provider: String,
}

async fn delete_provider(
    State(state): State<Shared>,
    Json(req): Json<ProviderRequest>,
) -> ApiResult<Json<Value>> {
    let name = req.provider.trim();
    if !valid_config_name(name) {
        return Err(bad_request("invalid provider name"));
    }
    let edited = settings::edit(|root| {
        crate::llm::manage::remove_provider(root, name)?;
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

async fn list_provider_models(
    State(state): State<Shared>,
    Json(req): Json<ProviderRequest>,
) -> ApiResult<Json<Value>> {
    let name = req.provider.trim().to_string();
    let config = {
        let live = state.live.read().unwrap();
        live.model
            .as_ref()
            .ok()
            .and_then(|(client, _)| client.providers().provider(&name).cloned())
            .or_else(|| {
                Providers::configured(&Settings::load().ok()?)
                    .get(&name)
                    .cloned()
            })
            .ok_or_else(|| bad_request(format!("unknown configured provider `{name}`")))?
    };
    let models =
        tokio::task::spawn_blocking(move || harness_core::llm::manage::list_models(&config))
            .await
            .map_err(|e| bad_request(format!("listing models failed: {e}")))?
            .map_err(|e| bad_request(format!("listing models failed: {e:#}")))?;
    Ok(Json(json!({"models": models})))
}

#[derive(Deserialize)]
struct DefaultModel {
    model: String,
}

/// Select only a model explicitly listed by a configured provider.
async fn default_model(
    State(state): State<Shared>,
    Json(req): Json<DefaultModel>,
) -> ApiResult<Json<Value>> {
    let spec = req.model.trim();
    let (settings, client) = settings::edit(|root| {
        let (name, model) = spec
            .split_once('/')
            .filter(|(_, model)| valid_model_name(model))
            .ok_or_else(|| anyhow!("use a configured provider/model"))?;
        let settings = Settings::parse(&serde_json::to_string(root)?)?;
        let provider = settings.providers.get(name);
        if provider.is_some_and(|p| !p.enabled) {
            bail!("provider `{name}` is disabled; enable it before choosing its model");
        }
        if !provider.is_some_and(|provider| provider.models.contains_key(model)) {
            bail!("unknown configured model `{spec}`");
        }
        root.insert("model".into(), json!(spec));
        let settings = Settings::parse(&serde_json::to_string(root)?)?;
        let providers = Providers::from_settings(&settings)?;
        if providers.default_model != spec {
            bail!("HARNESS_MODEL overrides the default model");
        }
        Ok((settings, Client::new(providers)?))
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    apply_client(state, settings, Ok(client)).await
}

/// Refresh another project's live providers after a user settings change.
async fn reload_providers(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let settings = Settings::load().map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, settings).await
}

/// Persisted settings may disable the last provider. Keep the UI usable
/// so it can re-enable one without restarting the server.
async fn reload_settings(state: Shared, settings: Settings) -> ApiResult<Json<Value>> {
    let client = match Providers::from_settings(&settings) {
        Ok(providers) => Client::new(providers).map_err(|e| format!("{e:#}")),
        Err(e) => Err(format!("{e:#}")),
    };
    apply_client(state, settings, client).await
}

async fn apply_client(
    state: Shared,
    settings: Settings,
    client: Result<Client, String>,
) -> ApiResult<Json<Value>> {
    let _guard = state.reload_lock.lock().await;
    crate::tools::bash::hide_env(settings.credential_vars());
    crate::tools::deepseek::configure(settings.deepseek.as_ref());
    let live = build_live(&state.extensions(), &state.reporter, &state.forks, client);
    let skipped = match &live.model {
        Ok((client, _)) => refresh_tasks(&state, Some(client)).1,
        Err(_) => 0,
    };
    *state.live.write().unwrap() = live;
    let info = info(State(state.clone())).await.0;
    Ok(Json(
        json!({"info": info, "running_tasks_kept_old_config": skipped}),
    ))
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
    let tool =
        tool.ok_or_else(|| api_error(StatusCode::NOT_FOUND, format!("unknown tool {name}")))?;
    let input = if req.input.is_null() {
        json!({})
    } else {
        req.input
    };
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
            bail!(
                "the pasted image #{} is a {}, not an image the API takes",
                image.n,
                image.media_type
            );
        }
        let bytes = BASE64
            .decode(image.data.as_bytes())
            .map_err(|e| anyhow!("the pasted image #{}: {e}", image.n))?;
        if bytes.len() as u64 > mentions::MAX_IMAGE_BYTES {
            bail!(
                "the pasted image #{} is over the {} limit",
                image.n,
                mentions::MAX_IMAGE_BYTES
            );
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
    let media = attachments
        .iter()
        .flat_map(|a| a.blocks.iter())
        .any(|b| matches!(b["type"].as_str(), Some("image" | "document")));
    if media && !multimodal {
        return Err(bad_request(format!(
            "model {model} does not support multimodal input (images or PDFs); enable \"multimodal\" for it in settings or switch to another model"
        )));
    }
    Ok(())
}

/// Why `skill` cannot run in the current task, if its fork agent is missing
/// or subagents are disabled. `None` when the skill can run.
fn skill_unavailable(state: &AppState, skill: &Skill) -> Option<String> {
    let fork = skill.fork.as_ref()?;
    if let Some(agent) = fork.agent.as_deref()
        && !state
            .extensions()
            .agent_defs
            .iter()
            .any(|d| d.name == agent)
    {
        let plugin = agent.split_once(':').map(|(name, _)| name);
        return Some(match plugin {
            Some(plugin) => format!(
                "needs agent `{agent}` from plugin `{plugin}`: enable and load the plugin first"
            ),
            None => format!("needs agent `{agent}`, which is not loaded"),
        });
    }
    if !subagents_enabled(state) {
        return Some("needs subagents enabled in 设置 → 能力".into());
    }
    None
}

/// What a task does for `line`: a turn on its message, where `/init` asks
/// for `AGENTS.md`, `/<skill> args` loads that skill (or runs it in a
/// subagent first, if it forks), `@path` mentions are attached and pasted
/// images resolve. Also returns the user event for the log.
async fn user_message(
    state: &Shared,
    line: &str,
    submitted: u64,
    scope: &Arc<sessions::Scope>,
    files: &FileTracker,
    images: &[PastedImage],
    client: &Client,
    def: Option<&AgentDef>,
) -> ApiResult<(Work, Value)> {
    let model = client.spec();
    let multimodal = client.multimodal();
    let mut turn_tools = None;
    // Both branches resolve mentions, pasted images and multimodal support
    // the same way; only the skill branch turns it into the skill's content
    // right away.
    let expand = |line: &str| -> ApiResult<mentions::Expanded> {
        let mut expanded = mentions::expand(line, files);
        expanded
            .attachments
            .extend(pasted_attachments(line, images).map_err(bad_request)?);
        check_multimodal(&expanded.attachments, model, multimodal)?;
        Ok(expanded)
    };
    let attached = |expanded: &mentions::Expanded| {
        tasks::media_blocks(expanded.attachments.iter().flat_map(|a| a.blocks.iter()))
    };
    let labels = |expanded: &mentions::Expanded| {
        expanded
            .attachments
            .iter()
            .map(|a| a.label.clone())
            .collect::<Vec<_>>()
    };
    let prompt = match line.strip_prefix('/') {
        Some(command) => {
            let (name, args) = command
                .split_once(char::is_whitespace)
                .unwrap_or((command, ""));
            let chrome = name.eq_ignore_ascii_case("chrome");
            if chrome || name.eq_ignore_ascii_case("browser") {
                if args.trim().is_empty() {
                    return Err(bad_request(format!("Add a request after /{name}")));
                }
                if chrome && !crate::chrome::installed() {
                    return Err(bad_request(
                        "Chrome extension is not installed; run `harness chrome install`",
                    ));
                }
                let tools = task_tools_with_browser(
                    state,
                    client,
                    def,
                    files,
                    &Forks::default(),
                    Browsers {
                        builtin: !chrome,
                        chrome,
                    },
                    scope,
                );
                if tools.get("browser").is_none()
                    && !tools.names().any(crate::chrome::tools::is_tool)
                {
                    return Err(bad_request(format!(
                        "The requested browser /{name} is unavailable for this task"
                    )));
                }
                turn_tools = Some(Box::new(tools));
                line.to_owned()
            } else if name == "init" {
                crate::prompt::init(args).map_err(bad_request)?
            } else if name == "memory" {
                if args.trim() != "tidy" {
                    return Err(bad_request("Only /memory tidy is a request to the model"));
                }
                harness_core::memory::TIDY.into()
            } else {
                let extensions = state.extensions();
                let skill = extensions
                    .skills
                    .iter()
                    .find(|s| s.name == name && s.user_invocable)
                    .ok_or_else(|| bad_request(format!("unknown command /{name} (try /help)")))?;
                if let Some(reason) = skill_unavailable(state, skill) {
                    return Err(bad_request(format!("Command /{name} cannot run: {reason}")));
                }
                let expanded = expand(line)?;
                let user = tasks::user_event(
                    line,
                    labels(&expanded),
                    expanded.warnings.clone(),
                    attached(&expanded),
                    None,
                    Some(submitted),
                );
                return Ok((
                    Work::Skill(
                        Box::new(skill.clone()),
                        args.into(),
                        expanded.into_content(line),
                    ),
                    user,
                ));
            }
        }
        None => line.to_string(),
    };
    let expanded = expand(line)?;
    let event = tasks::user_event(
        line,
        labels(&expanded),
        expanded.warnings.clone(),
        attached(&expanded),
        None,
        Some(submitted),
    );
    let content = expanded.into_content(&prompt);
    let work = match turn_tools {
        Some(tools) => Work::Browser(content, tools),
        None => Work::Turn(content),
    };
    Ok((work, event))
}

fn title_for(prompt: &str) -> String {
    crate::util::ellipsize(prompt.lines().next().unwrap_or("").trim(), 60)
}

/// Schedules enter through the same task creation and permission path as a
/// task the user starts in the composer.
async fn start_scheduled_task(
    state: Shared,
    title: String,
    prompt: String,
    model: Option<String>,
) -> ApiResult<Json<Value>> {
    create_task(
        State(state),
        Json(NewTask {
            prompt,
            agent: None,
            model,
            effort: None,
            subagent_model: None,
            project_id: None,
            images: Vec::new(),
            title: Some(title),
            worktree: false,
            isolation: None,
            browser_mode: None,
            orchestrator: false,
            parent: None,
        }),
    )
    .await
}

fn collect_runtime_tasks(snapshot: &Value, tasks: &mut Vec<Value>) {
    if let Some(items) = snapshot.get("tasks").and_then(Value::as_array) {
        tasks.extend(items.iter().cloned());
    }
    if let Some(agents) = snapshot.get("agents").and_then(Value::as_array) {
        for agent in agents {
            if let Some(runtime) = agent.get("runtime") {
                collect_runtime_tasks(runtime, tasks);
            }
        }
    }
}

/// Cross-session view of the resource scheduler: who holds each resource
/// and who is queued behind it, with session, task and subagent identity,
/// plus every running long-lived MCP task.
async fn runtime_resources(State(state): State<Shared>) -> Json<Value> {
    let entries: Vec<Value> = harness_core::tools::scheduling::snapshot()
        .into_iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "resources": entry.resources,
                "owner": entry.owner,
                "session": entry.session,
                "task": entry.task,
                "agent": entry.agent,
                "agent_type": entry.agent_type,
                "runtime_task": entry.runtime_task,
                "background": entry.background,
                "running": entry.running,
            })
        })
        .collect();
    let live: Vec<_> = state.tasks.lock().unwrap().values().cloned().collect();
    let mut tasks = Vec::new();
    for task in &live {
        collect_runtime_tasks(&task.runtime_snapshot(), &mut tasks);
    }
    Json(json!({ "entries": entries, "tasks": tasks }))
}

async fn list_tasks(State(state): State<Shared>) -> Json<Value> {
    let tasks = state.tasks.lock().unwrap();
    Json(Value::Array(
        tasks.values().rev().map(|t| t.summary()).collect(),
    ))
}

async fn get_task(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    Ok(Json(find_task(&state, id)?.summary()))
}

async fn list_subagents(
    State(state): State<Shared>,
    Path(id): Path<u64>,
) -> ApiResult<Json<Value>> {
    Ok(Json(Value::Array(find_task(&state, id)?.subagents.list())))
}

async fn get_subagent(
    State(state): State<Shared>,
    Path((id, agent_id)): Path<(u64, String)>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    Ok(Json(task.subagents.detail(&agent_id).map_err(|e| {
        api_error(StatusCode::NOT_FOUND, format!("{e:#}"))
    })?))
}

async fn stop_process(
    State(state): State<Shared>,
    Path((id, shell_id)): Path<(u64, String)>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    task.stop_process(&shell_id)
        .await
        .map_err(|e| api_error(StatusCode::NOT_FOUND, e))?;
    task.runtime.manager().flush().await.map_err(bad_request)?;
    Ok(Json(task.summary()))
}

async fn stop_subagent(
    State(state): State<Shared>,
    Path((id, agent_id)): Path<(u64, String)>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let stopped = task
        .subagents
        .stop(&agent_id, Some(true))
        .map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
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
        other => {
            return Err(bad_request(format!(
                "unknown answer `{other}` (allow, always or deny)"
            )));
        }
    };
    if !task.answer(question, answer) {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "nothing waits for that answer",
        ));
    }
    Ok(Json(json!({"answered": question})))
}

async fn answer_question(
    State(state): State<Shared>,
    Path((id, question)): Path<(u64, u64)>,
    Json(answer): Json<crate::tools::question::Answer>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    if !task
        .answer_question(question, answer)
        .map_err(bad_request)?
    {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "nothing waits for that answer",
        ));
    }
    Ok(Json(json!({"answered": question})))
}

fn session_json(m: &crate::session::Meta, task: Option<u64>) -> Value {
    json!({
        "id": m.id, "title": m.title, "model": m.model, "messages": m.messages,
        "created": m.created, "updated": m.updated, "elapsed": m.elapsed, "cwd": m.cwd,
        "task": task, "archived": m.archived, "browser_mode": m.browser_mode,
        "project_id": m.project_id,
        "orchestrator": m.orchestrator,
        "interrupted": m.interrupted && task.is_none(),
    })
}

async fn list_sessions(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let Some(store) = state.store.clone() else {
        return Ok(Json(json!([])));
    };
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let open: BTreeMap<String, u64> = state
        .tasks
        .lock()
        .unwrap()
        .values()
        .filter_map(|t| Some((t.session_id()?, t.id)))
        .collect();
    // Include archived conversations so clients can offer a restore action
    // and distinguish archived tasks from tasks that haven't saved yet.
    let sessions: Vec<Value> = store
        .list(&cwd)
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .into_iter()
        .map(|m| session_json(&m, open.get(&m.id).copied()))
        .collect();
    Ok(Json(Value::Array(sessions)))
}

/// Every saved conversation, whichever working directory it ran in. The
/// desktop sidebar lists the other projects' histories next to the current
/// one; their tasks belong to other services, so none is reported open.
async fn list_every_session(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let Some(store) = state.store.clone() else {
        return Ok(Json(json!([])));
    };
    let sessions: Vec<Value> = store
        .list_all()
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .into_iter()
        .map(|m| session_json(&m, None))
        .collect();
    Ok(Json(Value::Array(sessions)))
}

/// Saved conversations grouped by their project, each group's sessions in
/// storage order and the groups ordered by their most recently updated one.
async fn list_session_projects(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let Some(store) = state.store.clone() else {
        return Ok(Json(json!([])));
    };
    let sessions = store
        .list_all()
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut groups: BTreeMap<Option<String>, (u64, Vec<Value>)> = BTreeMap::new();
    for m in sessions {
        let latest = m.updated;
        let entry = groups
            .entry(m.project_id.clone())
            .or_insert_with(|| (latest, Vec::new()));
        entry.0 = entry.0.max(latest);
        entry.1.push(session_json(&m, None));
    }
    let mut groups: Vec<(Option<String>, u64, Vec<Value>)> = groups
        .into_iter()
        .map(|(project_id, (latest, sessions))| (project_id, latest, sessions))
        .collect();
    groups.sort_by(|a, b| b.1.cmp(&a.1));
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|(project_id, _, sessions)| json!({"project_id": project_id, "sessions": sessions}))
        .collect();
    Ok(Json(Value::Array(groups)))
}

#[derive(Deserialize)]
struct SetProject {
    #[serde(default)]
    project_id: Option<String>,
}

/// Moves a saved conversation into a project, or out of any with null.
async fn set_session_project(
    State(state): State<Shared>,
    Path(session): Path<String>,
    Json(req): Json<SetProject>,
) -> ApiResult<Json<Value>> {
    if let Some(id) = &req.project_id
        && (id.is_empty() || id.chars().count() > 128)
    {
        return Err(bad_request(
            "project_id must be a non-empty string of at most 128 characters or null",
        ));
    }
    let store = state
        .store
        .clone()
        .ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let (mut meta, messages) = store
        .load(&session)
        .map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    meta.project_id = req.project_id.clone();
    store
        .save(&meta, &messages)
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let Some(task) = find_live_session(&state, &session) {
        task.set_project_id(req.project_id);
    }
    Ok(Json(session_json(&meta, None)))
}

/// The title limit, in Unicode characters.
const TITLE_MAX_CHARS: usize = 20;
const PROJECT_TITLE_MAX_CHARS: usize = 40;

/// Validates and normalizes a session title: trimmed, non-empty and at most
/// `TITLE_MAX_CHARS` characters.
fn clean_session_title(title: &str) -> Result<String, String> {
    clean_title(title, TITLE_MAX_CHARS)
}

fn clean_title(title: &str, limit: usize) -> Result<String, String> {
    clean_title_within(title, Some(limit))
}

/// Trims a title and rejects empty or control-character titles; with a limit,
/// also rejects titles longer than that many Unicode characters.
fn clean_title_within(title: &str, limit: Option<usize>) -> Result<String, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("标题不能为空".into());
    }
    if let Some(limit) = limit {
        let count = title.chars().count();
        if count > limit {
            return Err(format!("标题最多 {limit} 个字符（当前 {count} 个）"));
        }
    }
    if title.chars().any(char::is_control) {
        return Err("标题不能包含控制字符".into());
    }
    Ok(title.to_string())
}

/// The loaded task recording `session`, if any.
fn find_live_session(state: &AppState, session: &str) -> Option<Arc<Task>> {
    state
        .tasks
        .lock()
        .unwrap()
        .values()
        .find(|t| t.session_id().as_deref() == Some(session))
        .cloned()
}

/// Stores `title` as the saved conversation's title and keeps a live task
/// recording it in step. Returns the saved session's JSON, or the task's
/// summary when only a live task exists.
fn store_session_title(
    state: &AppState,
    session: &str,
    title: &str,
    task: Option<&Arc<Task>>,
) -> ApiResult<Value> {
    let task = task.cloned().or_else(|| find_live_session(state, session));
    let store = state
        .store
        .clone()
        .ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let saved = match store.load(session) {
        Ok((mut meta, messages)) => {
            meta.title = title.to_string();
            store
                .save(&meta, &messages)
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            Some(meta)
        }
        Err(e) => {
            if task.is_some() {
                None
            } else {
                return Err(api_error(StatusCode::NOT_FOUND, format!("{e:#}")));
            }
        }
    };
    if let Some(task) = &task {
        task.set_title(title);
    }
    Ok(match saved {
        Some(meta) => session_json(&meta, task.as_ref().map(|t| t.id)),
        None => task
            .map(|t| t.summary())
            .unwrap_or_else(|| json!({"id": session, "title": title})),
    })
}

#[derive(Deserialize)]
struct SetTitle {
    title: String,
}

/// Renames a saved conversation, or a live task's conversation, as the
/// sidebar's rename action does.
async fn set_session_title(
    State(state): State<Shared>,
    Path(session): Path<String>,
    Json(req): Json<SetTitle>,
) -> ApiResult<Json<Value>> {
    let task = find_live_session(&state, &session);
    let limit = if task.as_ref().is_some_and(|t| t.orchestrator) {
        PROJECT_TITLE_MAX_CHARS
    } else {
        TITLE_MAX_CHARS
    };
    let title = clean_title(&req.title, limit).map_err(bad_request)?;
    Ok(Json(store_session_title(
        &state,
        &session,
        &title,
        task.as_ref(),
    )?))
}

#[derive(Deserialize)]
struct AutoTitle {
    /// A `provider/model` spec; absent or empty follows the configured
    /// title model, else the task's own model.
    #[serde(default)]
    model: Option<String>,
}

/// Asks a model for a short title for the conversation and saves it.
async fn auto_session_title(
    State(state): State<Shared>,
    Path(session): Path<String>,
    body: Option<Json<AutoTitle>>,
) -> ApiResult<Json<Value>> {
    let req = body
        .map(|Json(req)| req)
        .unwrap_or(AutoTitle { model: None });
    let requested = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let task = find_live_session(&state, &session);
    let store = state
        .store
        .clone()
        .ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let saved = store.load(&session).ok();
    if task.is_none() && saved.is_none() {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            format!("no such session {session}"),
        ));
    }
    // The task's first prompt, else the saved conversation's.
    let text = task
        .as_ref()
        .and_then(|t| t.first_user_text())
        .or_else(|| {
            saved
                .as_ref()
                .and_then(|(_, messages)| first_user_text_in(messages))
        })
        .ok_or_else(|| bad_request("该会话还没有用户消息，无法自动命名"))?;
    let client = title_client(&state, requested, task.as_deref())?;
    let title = generate_title(&client.for_conversation(&session), &text)
        .await
        .map_err(|e| api_error(StatusCode::BAD_GATEWAY, format!("自动命名失败：{e:#}")))?;
    Ok(Json(store_session_title(
        &state,
        &session,
        &title,
        task.as_ref(),
    )?))
}

/// The first user message's text in a saved conversation.
fn first_user_text_in(messages: &[crate::llm::Message]) -> Option<String> {
    messages
        .iter()
        .filter(|m| {
            m.role == "user"
                && !crate::agent::is_compacted(m)
                && !m.content.iter().any(|b| b["type"] == "tool_result")
        })
        .find_map(|m| tasks::user_text(&m.content))
}

/// Picks the client that names a conversation: the requested model, else the
/// configured title model, else the task's current model or the active default.
fn title_client(
    state: &AppState,
    requested: Option<&str>,
    task: Option<&Task>,
) -> ApiResult<Client> {
    let base = match task {
        Some(task) => task.current_client(state.live.read().unwrap().client()?),
        None => state.live.read().unwrap().client()?.clone(),
    };
    // Naming is a single short request; never send the advisor with it.
    let base = base.without_advisor();
    let settings_model = Settings::load()
        .ok()
        .and_then(|settings| settings.title_model)
        .filter(|m| !m.trim().is_empty());
    let spec = requested.map(str::to_string).or(settings_model);
    match spec {
        Some(spec) => base
            .switch(&spec)
            .map_err(|e| bad_request(format!("{e:#}"))),
        None => Ok(base),
    }
}

const TITLE_SYSTEM: &str = "你为会话生成一个简短标题。只输出标题本身，不超过 20 个字符，使用中文或英文；不要引号、句号、冒号或其他标点，不要解释。";

/// Asks `client` to name a conversation whose first user message is `text`.
async fn generate_title(client: &Client, text: &str) -> Result<String> {
    let excerpt = crate::util::ellipsize(text.trim(), 2000);
    let messages = vec![crate::llm::Message::user(vec![
        json!({"type": "text", "text": format!("对话的第一条用户消息：\n{excerpt}")}),
    ])];
    let response = client
        .create(TITLE_SYSTEM, &[], &messages, &mut |_| {})
        .await?;
    let raw: String = response
        .content
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    clean_generated_title(&raw).map_err(anyhow::Error::msg)
}

/// Cleans a model's title reply: first non-empty line, no surrounding quotes
/// or trailing punctuation. Longer replies are kept whole; the UI scrolls them.
fn clean_generated_title(raw: &str) -> Result<String, String> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| "模型没有返回标题".to_string())?;
    let outer = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '“' | '”' | '‘' | '’' | '「' | '」' | '『' | '』' | '`' | '*' | '#'
            )
    };
    let trailing = |c: char| {
        matches!(
            c,
            '.' | '。'
                | '，'
                | ','
                | '；'
                | ';'
                | '：'
                | ':'
                | '！'
                | '!'
                | '？'
                | '?'
                | '…'
                | '、'
        )
    };
    // Quotes, brackets and punctuation can nest ("\"Hi.\""), so strip until
    // the ends stop changing.
    let mut trimmed = line;
    loop {
        let next = trimmed
            .trim_matches(outer)
            .trim_end_matches(trailing)
            .trim_end_matches(outer);
        if next == trimmed {
            break;
        }
        trimmed = next;
    }
    if trimmed.is_empty() {
        return Err("模型返回的标题为空".into());
    }
    clean_title_within(trimmed, None)
}

/// Sets or clears the model that names conversations automatically.
async fn title_model(
    State(state): State<Shared>,
    Json(req): Json<SetOptionalModel>,
) -> ApiResult<Json<Value>> {
    set_optional_model(state, req, "title_model").await
}

async fn advisor_model(
    State(state): State<Shared>,
    Json(req): Json<SetOptionalModel>,
) -> ApiResult<Json<Value>> {
    if std::env::var("HARNESS_ADVISOR_MODEL").is_ok_and(|v| !v.is_empty()) {
        return Err(bad_request(
            "HARNESS_ADVISOR_MODEL 已覆盖顾问设置，请先取消环境变量。",
        ));
    }
    set_optional_model(state, req, "advisor_model").await
}

async fn set_optional_model(
    state: Shared,
    req: SetOptionalModel,
    key: &'static str,
) -> ApiResult<Json<Value>> {
    let spec = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let edited = settings::edit(|root| {
        match spec {
            Some(spec) => {
                let (name, model) = spec
                    .split_once('/')
                    .filter(|(_, model)| valid_model_name(model))
                    .ok_or_else(|| anyhow!("use a configured provider/model"))?;
                let settings = Settings::parse(&serde_json::to_string(root)?)?;
                let provider = settings.providers.get(name);
                if provider.is_some_and(|p| !p.enabled) {
                    bail!("provider `{name}` is disabled; enable it before choosing its model");
                }
                if !provider.is_some_and(|provider| provider.models.contains_key(model)) {
                    bail!("unknown configured model `{spec}`");
                }
                root.insert(key.into(), json!(spec));
            }
            None => {
                root.remove(key);
            }
        }
        Settings::parse(&serde_json::to_string(root)?)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    reload_settings(state, edited).await
}

#[derive(Deserialize)]
struct SetOptionalModel {
    #[serde(default)]
    model: Option<String>,
}

/// Goes on with a saved conversation in a new task, on the main agent; a
/// task that has it open already is returned instead.
async fn resume_session(
    State(state): State<Shared>,
    Path(session): Path<String>,
) -> ApiResult<Json<Value>> {
    resume_session_in(&state, &session).await
}

async fn resume_session_in(state: &Shared, session: &str) -> ApiResult<Json<Value>> {
    let _change = state.session_changes.lock().await;
    restore_session(state, session, Vec::new()).await
}

async fn restore_session(
    state: &Shared,
    session: &str,
    mut ancestors: Vec<String>,
) -> ApiResult<Json<Value>> {
    if let Some(task) = state
        .tasks
        .lock()
        .unwrap()
        .values()
        .find(|t| t.session_id().as_deref() == Some(session))
    {
        return Ok(Json(task.summary()));
    }
    let store = state
        .store
        .clone()
        .ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let (mut meta, mut messages) = store
        .load(session)
        .map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    // Open the original creator before exposing the child. This only
    // reconstructs idle tasks; viewing history never reruns commands.
    let mut parent = None;
    if let Some(id) = meta.parent_session_id.clone()
        && id != meta.id
        && !ancestors.contains(&id)
        && ancestors.len() < 32
        && !meta.archived
    {
        ancestors.push(meta.id.clone());
        if let Ok(headers) = store.list_all()
            && headers
                .iter()
                .any(|m| m.id == id && m.project_id == meta.project_id)
            && Box::pin(restore_session(state, &id, ancestors))
                .await
                .is_ok()
        {
            parent = find_live_session(state, &id);
        }
    }
    for (receipt, content) in store.pending_inputs(&meta.id).map_err(bad_request)? {
        meta.interrupted = true;
        meta.received.push(receipt);
        messages.push(crate::llm::Message::user(content));
    }
    let files = FileTracker::default();
    let browser = meta
        .browser_mode
        .as_deref()
        .map(BrowserMode::parse)
        .transpose()
        .map_err(bad_request)?
        .unwrap_or_default();
    let effort = meta
        .effort
        .as_deref()
        .map(Effort::parse)
        .transpose()
        .map_err(bad_request)?;
    let forks = Forks::default();
    let resume_scope = sessions::Scope::new();
    let mut notes = Vec::new();
    let worktree = match meta.worktree.clone() {
        Some(saved) => match Worktree::reopen(&saved) {
            Ok(tree) if tree.dir.exists() => {
                crate::subagent::worktree::protect(&tree.dir);
                Some(tree)
            }
            Ok(tree) => {
                notes.push(format!(
                    "its worktree {} is missing; it was not recreated automatically",
                    tree.dir.display()
                ));
                None
            }
            Err(e) => {
                notes.push(format!("its worktree could not be reopened: {e:#}"));
                None
            }
        },
        None => None,
    };
    let mut agent = {
        let live = state.live.read().unwrap();
        let client = live.client()?;
        let requested = meta.model.trim();
        let mut client = if requested.is_empty() {
            let fallback = client.clone();
            notes.push(format!(
                "its saved model is missing; continuing on {}",
                fallback.spec()
            ));
            fallback
        } else {
            match client.switch_resolved(requested) {
                Ok(client) => client,
                Err(e) => {
                    let fallback = client.clone();
                    notes.push(format!(
                        "its saved model `{requested}` is unavailable ({e:#}); continuing on {}",
                        fallback.spec()
                    ));
                    fallback
                }
            }
        };
        if let Some(effort) = effort {
            client.set_effort(Some(effort));
        }
        let mut tools = task_tools_with_browser(
            state,
            &client,
            None,
            &files,
            &forks,
            Browsers::session(),
            &resume_scope,
        );
        if let Some(saved) = &meta.tools {
            tools.retain(|tool| saved.iter().any(|name| name == tool.name()));
        }
        if meta.orchestrator {
            coordinator_tools(&mut tools);
        }
        let system = match &meta.system {
            Some(system) => harness_workspace::workdir::sync(
                worktree.as_ref().map(|t| t.workdir.clone()),
                || {
                    crate::prompt::instructions::Instructions::current()
                        .refresh(system)
                        .unwrap_or_else(|| system.clone())
                },
            ),
            None if meta.orchestrator => harness_workspace::workdir::sync(
                worktree.as_ref().map(|t| t.workdir.clone()),
                || crate::prompt::orchestrator(&tools),
            ),
            None => base_system_prompt(None, &tools, worktree.as_ref(), browser),
        };
        Agent::new(client, tools, system)
    };
    if let Some(recovery) = store.runtime() {
        agent
            .runtime()
            .manager()
            .bind(&recovery, &meta.id)
            .map_err(|e| api_error(StatusCode::CONFLICT, format!("{e:#}")))?;
    }
    agent.restore(messages);
    if let Some(dir) = crate::session::checkpoint::session_dir(&meta.id)
        && let Err(e) = agent.file_history().load(dir, agent.messages())
    {
        notes.push(format!("its checkpoints were not loaded: {e:#}"));
    }
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let task = Task::resumed(
        id,
        files,
        agent,
        forks,
        store,
        meta,
        worktree,
        browser,
        state.workspace.as_ref().map(|ws| ws.archive.clone()),
        resume_scope,
    );
    task.persist_worktree();
    if let Some(parent) = parent {
        task.set_parent(Arc::downgrade(&parent));
    }
    {
        let agent = task.agent.lock().await;
        task.replay(&agent);
    }
    for note in notes {
        task.push(json!({"type": "hook", "message": note}));
    }
    // Two renderers (or rapid clicks) can request the same history concurrently.
    let mut tasks = state.tasks.lock().unwrap();
    let session = task.session_id();
    if let Some(existing) = tasks.values().find(|t| t.session_id() == session) {
        return Ok(Json(existing.summary()));
    }
    tasks.insert(id, task.clone());
    Ok(Json(task.summary()))
}

#[cfg(test)]
mod restore_tests {
    use super::*;
    use crate::llm::Providers;
    use crate::session::{self, Meta, Store};

    fn test_state(store: Store) -> Shared {
        let reporter: Reporter = Arc::new(|_| {});
        let extensions = Arc::new(ExtensionState {
            base_tools: ToolRegistry::new(),
            skills: Arc::new(Vec::new()),
            agent_defs: Arc::new(Vec::new()),
            mcp: Value::Null,
            active: Some(settings::Desktop::default()),
            desktop_mcp: crate::extensions::mcp::Servers::default(),
            disabled_skills: Arc::new(Vec::new()),
            plugins: Value::Null,
        });
        let settings = Settings::parse(
            r#"{
                "providers": {"test": {
                    "protocol": "anthropic",
                    "base_url": "http://127.0.0.1:9",
                    "api_key": "test-key"
                }},
                "model": "test/model"
            }"#,
        )
        .unwrap();
        let providers = Providers::from_parts(&settings, &|_: &str| None).unwrap();
        let live = build_live(
            &extensions,
            &reporter,
            &Forks::default(),
            Ok(Client::new(providers).unwrap()),
        );
        Arc::new(AppState {
            desktop_config: settings::Desktop::default(),
            extensions: RwLock::new(extensions),
            reload_lock: Default::default(),
            reporter,
            forks: Forks::default(),
            live: RwLock::new(live),
            tasks: Mutex::new(BTreeMap::new()),
            session_changes: tokio::sync::Mutex::new(()),
            next_id: AtomicU64::new(1),
            token: "test".into(),
            workspace: None,
            store: Some(store),
            history: None,
            schedules: None,
        })
    }

    fn meta(id: &str, cwd: &str, project: Option<&str>, archived: bool) -> Meta {
        Meta {
            id: id.into(),
            archived,
            cwd: cwd.into(),
            title: id.into(),
            model: "test/model".into(),
            system: None,
            tools: None,
            effort: None,
            browser_mode: None,
            project_id: project.map(str::to_string),
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 0,
            updated: 0,
            messages: 1,
            elapsed: 0,
            worktree: None,
        }
    }

    #[tokio::test]
    async fn restore_links_parent_from_any_workspace_and_reads_pending_notification() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = std::env::current_dir().unwrap().display().to_string();
        let path = dir.path().join("data.db");
        let store = crate::storage::open(&path, cwd.clone()).unwrap();
        let parent_id = session::new_id();
        let child_id = session::new_id();
        let mut parent = meta(&parent_id, "/other/workspace", Some("proj"), true);
        parent.cwd = cwd.clone();
        let mut child = meta(&child_id, &cwd, Some("proj"), false);
        child.parent_session_id = Some(parent_id.clone());
        let message = crate::llm::Message::user(vec![json!({"type":"text","text":"hi"})]);
        store.save(&parent, std::slice::from_ref(&message)).unwrap();
        store.save(&child, std::slice::from_ref(&message)).unwrap();
        let notification = vec![
            json!({"type":"text","text":"<session-notification>child done</session-notification>"}),
        ];
        store.enqueue_input(&parent_id, &notification).unwrap();

        let state = test_state(store);
        let restored = restore_session(&state, &child_id, Vec::new()).await;
        assert!(restored.is_ok(), "{:?}", restored.err());
        let tasks = state.tasks.lock().unwrap();
        let child = tasks
            .values()
            .find(|t| t.session_id().as_deref() == Some(child_id.as_str()))
            .unwrap();
        assert_eq!(
            child.parent_session_id().as_deref(),
            Some(parent_id.as_str())
        );
        assert!(
            tasks
                .values()
                .any(|t| t.session_id().as_deref() == Some(parent_id.as_str()))
        );
        drop(tasks);

        // The parent's notification stayed queued for the next parent open,
        // and the child records the parent so later completions can be saved.
        let pending = state
            .store
            .as_ref()
            .unwrap()
            .pending_inputs(&parent_id)
            .unwrap();
        assert_eq!(pending.len(), 1);
    }

    #[tokio::test]
    async fn restore_reuses_persisted_setup_and_effort() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = std::env::current_dir().unwrap().display().to_string();
        let store = crate::storage::open(&dir.path().join("data.db"), cwd.clone()).unwrap();
        let state = test_state(store.clone());
        let message = crate::llm::Message::user(vec![json!({"type":"text","text":"hi"})]);

        // An old session has no saved setup: rebuild from the current
        // environment and keep that rebuilt prefix for later saves.
        let old_id = session::new_id();
        let old = meta(&old_id, &cwd, None, false);
        store.save(&old, std::slice::from_ref(&message)).unwrap();
        let _ = restore_session(&state, &old_id, Vec::new()).await.unwrap();
        let (fallback_system, fallback_tools) = {
            let tasks = state.tasks.lock().unwrap();
            let task = tasks
                .values()
                .find(|t| t.session_id().as_deref() == Some(old_id.as_str()))
                .unwrap();
            let agent = task.agent.lock().await;
            (
                agent.system().to_string(),
                agent.tools().names().map(str::to_owned).collect::<Vec<_>>(),
            )
        };
        assert!(!fallback_system.is_empty());
        assert!(!fallback_tools.is_empty());
        let kept = fallback_tools[0].clone();

        let id = session::new_id();
        let mut saved = meta(&id, &cwd, None, false);
        saved.system = Some("persisted system prefix".into());
        saved.tools = Some(vec![kept.clone()]);
        saved.effort = Some("high".into());
        store.save(&saved, std::slice::from_ref(&message)).unwrap();
        let restored = restore_session(&state, &id, Vec::new()).await.unwrap();
        assert_eq!(restored["status"], "idle");
        let tasks = state.tasks.lock().unwrap();
        let task = tasks
            .values()
            .find(|t| t.session_id().as_deref() == Some(id.as_str()))
            .unwrap();
        let agent = task.agent.lock().await;
        assert_eq!(agent.system(), "persisted system prefix");
        assert_eq!(agent.tools().names().collect::<Vec<_>>(), vec![kept]);
        assert_eq!(
            agent.client().effort_override().map(|e| e.as_str()),
            Some("high")
        );
    }

    #[tokio::test]
    async fn restore_falls_back_when_saved_model_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = std::env::current_dir().unwrap().display().to_string();
        let store = crate::storage::open(&dir.path().join("data.db"), cwd.clone()).unwrap();
        let state = test_state(store.clone());
        let id = session::new_id();
        let mut saved = meta(&id, &cwd, None, false);
        saved.model = "test/".into();
        let message = crate::llm::Message::user(vec![json!({"type":"text","text":"hi"})]);
        store.save(&saved, std::slice::from_ref(&message)).unwrap();
        let restored = restore_session(&state, &id, Vec::new()).await;
        assert!(restored.is_ok(), "{:?}", restored.err());
        let tasks = state.tasks.lock().unwrap();
        let task = tasks
            .values()
            .find(|t| t.session_id().as_deref() == Some(id.as_str()))
            .unwrap();
        let agent = task.agent.lock().await;
        assert_eq!(agent.client().spec(), "test/model");
        drop(agent);
        drop(tasks);

        // A session saved before model specs were recorded follows the
        // configured default instead, with the same visible notice.
        let missing_id = session::new_id();
        let mut missing = meta(&missing_id, &cwd, None, false);
        missing.model = String::new();
        store
            .save(&missing, std::slice::from_ref(&message))
            .unwrap();
        let restored = restore_session(&state, &missing_id, Vec::new()).await;
        assert!(restored.is_ok(), "{:?}", restored.err());
        let tasks = state.tasks.lock().unwrap();
        let task = tasks
            .values()
            .find(|t| t.session_id().as_deref() == Some(missing_id.as_str()))
            .unwrap();
        let agent = task.agent.lock().await;
        assert_eq!(agent.client().spec(), "test/model");
    }

    fn conversation() -> Vec<crate::llm::Message> {
        vec![
            crate::llm::Message::user(vec![json!({"type":"text","text":"first"})]),
            crate::llm::Message {
                role: "assistant",
                content: vec![json!({"type":"text","text":"one"})],
                source: None,
                at: None,
            },
            crate::llm::Message::user(vec![json!({"type":"text","text":"second"})]),
            crate::llm::Message {
                role: "assistant",
                content: vec![json!({"type":"text","text":"two"})],
                source: None,
                at: None,
            },
        ]
    }

    #[test]
    fn fork_cut_after_a_reply_keeps_the_prompt_and_its_reply() {
        let messages = conversation();
        // `conversation` has two prompts: "first" (index 0) and "second" (2).
        assert_eq!(fork_messages(&messages, Some(0)).unwrap().len(), 2);
        assert_eq!(fork_messages(&messages, Some(1)).unwrap().len(), 4);
        assert!(fork_messages(&messages, Some(2)).is_err());
        assert_eq!(fork_messages(&messages, None).unwrap().len(), 4);
    }

    #[test]
    fn fork_cut_skips_tool_results_and_compaction_notices() {
        let mut messages = conversation();
        let mut tool_result = crate::llm::Message::user(vec![json!({
            "type": "tool_result", "tool_use_id": "t1", "content": "ok"
        })]);
        tool_result.source = None;
        messages.insert(2, tool_result);
        let mut compaction = crate::llm::Message::user(vec![json!({
            "type": "text",
            "text": "This conversation was compacted to fit the context window. The summary below was written by the model that did the work so far, and replaces the earlier turns; the user's messages from them are above. Build on the work already done and avoid repeating it."
        })]);
        compaction.source = None;
        messages.insert(3, compaction);
        // [first, one, tool_result, compaction, second, two]
        assert_eq!(fork_messages(&messages, Some(0)).unwrap().len(), 4);
        assert_eq!(fork_messages(&messages, Some(1)).unwrap().len(), 6);
        assert!(fork_messages(&messages, Some(2)).is_err());
    }

    #[tokio::test]
    async fn fork_session_api_lands_the_cut_in_a_new_idle_task() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = std::env::current_dir().unwrap().display().to_string();
        let store = crate::storage::open(&dir.path().join("data.db"), cwd.clone()).unwrap();
        let id = session::new_id();
        let source = meta(&id, &cwd, None, false);
        store.save(&source, &conversation()).unwrap();
        let state = test_state(store.clone());

        let full = fork_session(
            State(state.clone()),
            Path(id.clone()),
            Some(Json(ForkBody::default())),
        )
        .await
        .unwrap();
        let (_, all) = store.load(full["session_id"].as_str().unwrap()).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(full["status"], "idle");

        let cut = fork_session(
            State(state.clone()),
            Path(id),
            Some(Json(ForkBody { turn: Some(0) })),
        )
        .await
        .unwrap();
        let (cut_meta, kept) = store.load(cut["session_id"].as_str().unwrap()).unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(cut_meta.messages, 2);
        assert!(cut_meta.title.ends_with(" (fork)"));
        assert_eq!(cut["status"], "idle");

        let missing = fork_session(
            State(state),
            Path(cut_meta.id),
            Some(Json(ForkBody { turn: Some(9) })),
        )
        .await;
        assert_eq!(missing.unwrap_err().0, StatusCode::BAD_REQUEST);
    }
}

#[derive(Deserialize, Default)]
struct ForkBody {
    /// Zero-based user-prompt index whose completed reply is included in the
    /// fork. Absent forks the whole conversation.
    #[serde(default)]
    turn: Option<usize>,
}

/// Cuts `messages` after the completed reply to user prompt `turn`.
fn fork_messages(
    messages: &[crate::llm::Message],
    turn: Option<usize>,
) -> Result<&[crate::llm::Message], String> {
    let Some(turn) = turn else {
        return Ok(messages);
    };
    let start = tasks::user_prompt_message(messages, turn)
        .ok_or_else(|| format!("there is no user prompt {} to fork from", turn + 1))?;
    let end = messages[start + 1..]
        .iter()
        .position(|message| tasks::user_prompt_message(std::slice::from_ref(message), 0).is_some())
        .map(|offset| start + 1 + offset)
        .unwrap_or(messages.len());
    Ok(&messages[..end])
}

/// Saves a fork of `meta` and `messages` as a new session, then opens it as
/// an idle task on the main agent.
async fn fork_into_task(
    state: &Shared,
    store: crate::session::Store,
    meta: &crate::session::Meta,
    messages: &[crate::llm::Message],
    turn: Option<usize>,
) -> ApiResult<Json<Value>> {
    let messages = fork_messages(messages, turn).map_err(bad_request)?;
    if messages.is_empty() {
        return Err(bad_request(
            "nothing to fork: the conversation has no completed turns",
        ));
    }
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let fork = crate::session::fork_meta(meta, cwd, messages.len());
    store
        .save(&fork, messages)
        .map_err(|e| bad_request(format!("saving the forked session: {e:#}")))?;
    resume_session_in(state, &fork.id).await
}

/// Forks a saved conversation into a new idle task.
async fn fork_session(
    State(state): State<Shared>,
    Path(session): Path<String>,
    body: Option<Json<ForkBody>>,
) -> ApiResult<Json<Value>> {
    let store = state
        .store
        .clone()
        .ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let (meta, messages) = store
        .load(&session)
        .map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    let turn = body.and_then(|Json(body)| body.turn);
    fork_into_task(&state, store, &meta, &messages, turn).await
}

/// Forks a task's conversation into a new idle task.
async fn fork_task(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    body: Option<Json<ForkBody>>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let (meta, messages) = {
        let mut agent = task.agent.try_lock().map_err(|_| {
            api_error(
                StatusCode::CONFLICT,
                "cannot fork while the task runs; wait until it is idle",
            )
        })?;
        task.ensure_loaded(&mut agent);
        let messages = agent.conversation();
        let meta = crate::session::Meta {
            id: task.session_id().unwrap_or_default(),
            archived: false,
            cwd: String::new(),
            title: task.title(),
            model: agent.model().to_string(),
            system: Some(agent.system().to_string()),
            tools: Some(agent.tools().names().map(str::to_owned).collect()),
            effort: agent
                .client()
                .effort_override()
                .map(|e| e.as_str().to_string()),
            browser_mode: Some(task.browser_mode.lock().unwrap().as_str().to_owned()),
            project_id: task.project_id(),
            orchestrator: task.orchestrator,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 0,
            updated: 0,
            messages: messages.len(),
            elapsed: 0,
            worktree: None,
        };
        (meta, messages)
    };
    let store = state
        .store
        .clone()
        .ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let turn = body.and_then(|Json(body)| body.turn);
    fork_into_task(&state, store, &meta, &messages, turn).await
}

async fn list_checkpoints(
    State(state): State<Shared>,
    Path(id): Path<u64>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let agent = task
        .agent
        .try_lock()
        .map_err(|_| api_error(StatusCode::CONFLICT, "the task is running"))?;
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

async fn rewind_task(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(req): Json<Rewind>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    if !req.code && !req.conversation {
        return Err(bad_request(
            "say what to restore: code, conversation or both",
        ));
    }
    let mut agent = task
        .agent
        .try_lock()
        .map_err(|_| api_error(StatusCode::CONFLICT, "cannot rewind while the task runs"))?;
    task.ensure_loaded(&mut agent);
    let prompt = task
        .rewind(&mut agent, req.message, req.code, req.conversation)
        .map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(json!({"prompt": prompt})))
}

#[derive(Deserialize)]
struct SetMode {
    mode: String,
}

#[derive(Deserialize)]
struct ChromeStatus {
    task: Option<u64>,
    #[serde(default)]
    args: Vec<String>,
}

async fn chrome_status(
    State(state): State<Shared>,
    Json(req): Json<ChromeStatus>,
) -> ApiResult<Json<Value>> {
    let automatic = Browsers::session().chrome;
    let lines = if let Some(id) = req.task {
        let task = find_task(&state, id)?;
        if req.args.first().is_some_and(|arg| arg != "status") && task.is_active() {
            return Err(bad_request(
                "Wait for the turn to finish before changing the Chrome connection",
            ));
        }
        let session = task
            .session_id()
            .ok_or_else(|| bad_request("Chrome requires a saved conversation"))?;
        crate::chrome::conversation(&session, &req.args, true).await
    } else {
        crate::chrome::status().await
    }
    .map_err(bad_request)?;
    Ok(Json(json!({"lines": lines, "automatic": automatic})))
}

#[derive(Deserialize)]
struct SetBrowser {
    mode: BrowserMode,
}

async fn set_browser(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(req): Json<SetBrowser>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    if task.is_active() {
        return Err(api_error(
            StatusCode::CONFLICT,
            "cannot switch browser while the task runs",
        ));
    }
    let mut agent = task.agent.try_lock().map_err(|_| {
        api_error(
            StatusCode::CONFLICT,
            "cannot change browser preference while the task is busy",
        )
    })?;
    task.ensure_loaded(&mut agent);
    validate_preference(agent.tools(), req.mode)?;
    let system = if task.orchestrator {
        harness_workspace::workdir::sync(task.worktree.as_ref().map(|t| t.workdir.clone()), || {
            crate::prompt::orchestrator(agent.tools())
        })
    } else {
        base_system_prompt(
            task.def.as_ref(),
            agent.tools(),
            task.worktree.as_ref(),
            req.mode,
        )
    };
    agent.set_system(system);
    task.set_browser_mode(req.mode);
    Ok(Json(task.summary()))
}

async fn get_permissions(
    State(state): State<Shared>,
    Path(id): Path<u64>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let rules: Vec<Value> = task
        .permissions
        .rules()
        .into_iter()
        .map(|(name, rules)| json!({"name": name, "rules": rules}))
        .collect();
    Ok(Json(json!({
        "mode": task.permissions.mode().as_str(),
        "rules": rules,
    })))
}

async fn set_mode(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(req): Json<SetMode>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let mode = crate::security::permissions::Mode::parse(&req.mode).map_err(bad_request)?;
    task.permissions.set_mode(mode);
    task.push(json!({"type": "permission_mode", "mode": mode.as_str()}));
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct NewTask {
    browser_mode: Option<BrowserMode>,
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
    /// Explicit checkout choice: `worktree` isolates, `current`/`none`
    /// keeps the main checkout even under automatic isolation, absent
    /// follows `worktree.auto_isolation`.
    isolation: Option<String>,
    /// The project the new conversation belongs to, if any.
    project_id: Option<String>,
    /// A project coordinator: it dispatches work to other sessions instead of
    /// doing it itself, and gets only the session_* tools.
    #[serde(default)]
    orchestrator: bool,
    /// The session that created this one with `session_create`; its finished
    /// turns report back to that session.
    #[serde(skip)]
    parent: Option<std::sync::Weak<Task>>,
}

async fn create_task(
    State(state): State<Shared>,
    Json(req): Json<NewTask>,
) -> ApiResult<Json<Value>> {
    let submitted = crate::session::now();
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err(bad_request("the prompt is empty"));
    }
    let def = match req
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty() && *a != "main")
    {
        Some(name) => Some(
            state
                .extensions()
                .agent_defs
                .iter()
                .find(|d| d.name == name)
                .cloned()
                .ok_or_else(|| bad_request(format!("unknown agent type {name}")))?,
        ),
        None => None,
    };
    if def.is_some() && !subagents_enabled(&state) {
        return Err(bad_request("Subagents require enabled subagents"));
    }
    let expanded;
    let prompt = if let Some(first) = def
        .as_ref()
        .and_then(|d| d.profile.initial_prompt.as_deref())
        .filter(|_| !crate::prompt::is_init(prompt))
    {
        expanded = format!("{first}\n{prompt}");
        expanded.trim()
    } else {
        prompt
    };
    let orchestrator = req.orchestrator;
    if orchestrator && let Some(title) = &req.title {
        clean_title(title, PROJECT_TITLE_MAX_CHARS).map_err(bad_request)?;
    }
    if orchestrator && !subagents_enabled(&state) {
        return Err(bad_request(
            "Project coordinators require enabled subagents",
        ));
    }
    let project_id = match (req.project_id.clone(), orchestrator) {
        (Some(id), _) => Some(id),
        (None, true) => Some(format!("project-{}", crate::session::new_id())),
        (None, false) => None,
    };
    let scope = sessions::Scope::new();
    let files = FileTracker::default();
    let forks = Forks::default();
    let explicit = match req
        .isolation
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some("worktree") => Some(true),
        Some("current" | "none") => Some(false),
        Some(other) => {
            return Err(bad_request(format!(
                "unknown isolation `{other}`; use worktree or current"
            )));
        }
        None if req.worktree => Some(true),
        None => None,
    };
    let browser = req.browser_mode.unwrap_or_default();
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let (mut client, tools) = {
        let live = state.live.read().unwrap();
        let client = live.client()?;
        // The chosen model, else what the `agent` tool would use.
        let mut client = match (
            req.model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty()),
            &def,
            &live.model,
        ) {
            (Some(spec), _, _) => client.switch(spec),
            (None, Some(def), Ok((_, agent_tool))) => agent_tool.client_for(def),
            _ => Ok(client.clone()),
        }
        .map_err(|e| bad_request(format!("{e:#}")))?;
        if let Some(effort) = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            let effort = Effort::parse(effort).map_err(|e| bad_request(format!("{e:#}")))?;
            client.set_effort(Some(effort));
        }
        // A subagent type dispatch carries no subagents: only a main-agent
        // task has a subagent model to choose.
        if def.is_none()
            && let Some(model) = req
                .subagent_model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
        {
            client
                .set_subagent_model(Some(model))
                .map_err(|e| bad_request(format!("{e:#}")))?;
        }
        let mut tools = task_tools_with_browser(
            &state,
            &client,
            def.as_ref(),
            &files,
            &forks,
            Browsers::session(),
            &scope,
        );
        if orchestrator {
            // The coordinator dispatches to project sessions instead of working
            // itself: it gets the session_* tools and nothing that changes the
            // workspace.
            coordinator_tools(&mut tools);
        }
        (client, tools)
    };
    let writer = !orchestrator && tools.writes_workspace();
    let cwd = std::env::current_dir()
        .map_err(|e| bad_request(format!("finding the working directory: {e}")))?;
    let mut allocation = crate::subagent::worktree::WorktreeAllocator::lease(
        explicit,
        writer,
        crate::tools::scheduling::Requester {
            owner: format!("web task {id}"),
            task: Some(id),
            ..Default::default()
        },
        cwd,
        None,
    )
    .await
    .map_err(|e| bad_request(format!("Could not make a git worktree: {e:#}")))?;
    let worktree = allocation.tree.take();
    let notice = allocation.notice.take();
    let intent = allocation.take_intent();
    let mut system;
    if orchestrator {
        system =
            harness_workspace::workdir::sync(worktree.as_ref().map(|t| t.workdir.clone()), || {
                crate::prompt::orchestrator(&tools)
            });
    } else {
        validate_preference(&tools, browser)?;
        system = base_system_prompt(def.as_ref(), &tools, worktree.as_ref(), browser);
    }
    if let Some(notice) = &notice {
        system.push_str("\n\n");
        system.push_str(notice);
    }
    if req.effort.as_deref().is_none_or(|s| s.trim().is_empty())
        && let Some(effort) = def.as_ref().and_then(|d| d.effort)
    {
        client.set_effort(Some(effort));
    }
    let mut agent = Agent::new(client, tools, system);
    if let Some(def) = &def {
        agent.set_profile(def);
    }
    agent.set_git_status(true);
    let (work, user) = user_message(
        &state,
        prompt,
        submitted,
        &scope,
        &files,
        &req.images,
        agent.client(),
        def.as_ref(),
    )
    .await?;
    let explicit_title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let title = explicit_title.clone().unwrap_or_else(|| title_for(prompt));
    let parent = req.parent;
    let first_prompt = prompt.to_string();
    let title_model_override = req.model.clone();
    let task = Task::new(
        id,
        title,
        def,
        files,
        agent,
        forks,
        worktree,
        intent,
        state.store.clone(),
        browser,
        state.workspace.as_ref().map(|ws| ws.archive.clone()),
        orchestrator,
        scope,
    );
    if let Some(recovery) = state.store.as_ref().and_then(|store| store.runtime())
        && let Some(session) = task.session_id()
    {
        task.runtime
            .manager()
            .bind(&recovery, &session)
            .map_err(bad_request)?;
    }
    if allocation.attempted && !allocation.recorded {
        task.runtime
            .manager()
            .worktree_setup(allocation.elapsed.unwrap_or_default(), allocation.failed);
    }
    task.persist_worktree();
    if let Some(notice) = notice {
        task.push(json!({"type": "note", "text": notice}));
    }
    if project_id.is_some() {
        task.set_project_id(project_id);
    }
    if let Some(parent) = parent {
        task.set_parent(parent);
    }
    state.tasks.lock().unwrap().insert(id, task.clone());
    task.start(work, user).map_err(bad_request)?;
    if explicit_title.is_none() {
        let state = state.clone();
        let weak = Arc::downgrade(&task);
        tokio::spawn(async move {
            let Some(live) = weak.upgrade() else { return };
            // Priority: the configured title model, else the task's model.
            let settings_model = Settings::load()
                .ok()
                .and_then(|settings| settings.title_model)
                .filter(|m| !m.trim().is_empty());
            let requested = settings_model.or(title_model_override);
            let Ok(client) = title_client(&state, requested.as_deref(), Some(&live)) else {
                return;
            };
            let client = match live.session_id() {
                Some(id) => client.for_conversation(&id),
                None => client,
            };
            let Ok(title) = generate_title(&client, &first_prompt).await else {
                return;
            };
            // A cancelled, deleted or renamed task keeps its current title.
            let Some(live) = weak.upgrade() else { return };
            if live.is_active() && live.title() == title_for(&first_prompt) {
                live.set_title(&title);
            }
        });
    }
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct NewMessage {
    prompt: String,
    #[serde(default)]
    delivery: harness_core::runtime::Delivery,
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
    let submitted = crate::session::now();
    let task = find_task(&state, id)?;
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err(bad_request("the prompt is empty"));
    }
    let (work, user) = match prompt
        .strip_prefix("/compact")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        Some(focus) => {
            let focus = Some(focus.trim())
                .filter(|f| !f.is_empty())
                .map(String::from);
            (
                Work::Compact(focus),
                tasks::user_event(
                    prompt,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    Some(submitted),
                ),
            )
        }
        None => {
            let client = task.current_client(state.live.read().unwrap().client()?);
            user_message(
                &state,
                prompt,
                submitted,
                &task.session_scope,
                &task.files,
                &req.images,
                &client,
                task.def.as_ref(),
            )
            .await?
        }
    };
    task.send_with_delivery(work, user, req.delivery)
        .map_err(|e| api_error(StatusCode::CONFLICT, e))?;
    Ok(Json(task.summary()))
}

/// Takes back a message sent while the task runs that the model has not read
/// yet, for the composer.
async fn withdraw_message(
    State(state): State<Shared>,
    Path((id, message)): Path<(u64, u64)>,
) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    let event = task
        .withdraw(message)
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| {
            api_error(
                StatusCode::CONFLICT,
                "the model has read this message already",
            )
        })?;
    Ok(Json(
        json!({"text": event["text"], "images": event["images"], "task": task.summary()}),
    ))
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
    let client = client
        .switch(&req.model)
        .map_err(|e| bad_request(format!("{e:#}")))?;
    let mut agent = task
        .agent
        .try_lock()
        .map_err(|_| api_error(StatusCode::CONFLICT, "cannot switch models while running"))?;
    task.ensure_loaded(&mut agent);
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
    let effort = match req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty() && *e != "auto" && *e != "default")
    {
        Some(level) => Some(Effort::parse(level).map_err(|e| bad_request(format!("{e:#}")))?),
        None => None,
    };
    let mut agent = task
        .agent
        .try_lock()
        .map_err(|_| api_error(StatusCode::CONFLICT, "cannot change effort while running"))?;
    task.ensure_loaded(&mut agent);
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
    let model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let mut agent = task.agent.try_lock().map_err(|_| {
        api_error(
            StatusCode::CONFLICT,
            "cannot change the subagent model while running",
        )
    })?;
    task.ensure_loaded(&mut agent);
    task.set_subagent_model(&mut agent, model)
        .map_err(|e| bad_request(format!("{e:#}")))?;
    drop(agent);
    Ok(Json(task.summary()))
}

async fn cancel_task(State(state): State<Shared>, Path(id): Path<u64>) -> ApiResult<Json<Value>> {
    let task = find_task(&state, id)?;
    if !task.cancel() {
        return Err(api_error(StatusCode::CONFLICT, "the task is not running"));
    }
    task.save_cancelled().await;
    Ok(Json(task.summary()))
}

#[derive(Deserialize)]
struct DeleteTask {
    /// Session-list actions must not cancel work or target a reused task id.
    session: Option<String>,
}

async fn delete_task(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Query(req): Query<DeleteTask>,
) -> ApiResult<Json<Value>> {
    let task = {
        let mut tasks = state.tasks.lock().unwrap();
        if tasks
            .get(&id)
            .is_some_and(|task| task.runtime.manager().has_detached())
        {
            return Err(api_error(
                StatusCode::CONFLICT,
                "请先接管或停止恢复中的进程",
            ));
        }
        if let Some(session) = req.session
            && let Some(task) = tasks.get(&id)
            && (task.session_id().as_deref() != Some(session.as_str()) || task.is_active())
        {
            return Err(api_error(StatusCode::CONFLICT, "会话已切换或任务正在运行"));
        }
        tasks
            .remove(&id)
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "no such task"))?
    };
    task.interrupt_for_shutdown();
    // Open event streams may keep the task alive for a while; its subagents
    // stop now.
    task.subagents.reset();
    let worktree_report = task.settle_worktree();
    let session = task.session_id();
    // Once the cancelled turn lets go of the agent — after its last autosave —
    // the conversation goes with the task.
    tokio::spawn(async move {
        task.agent.lock().await.end_session("other").await;
        drop_session(&state, session.as_deref());
    });
    let mut response = json!({"deleted": id});
    if let Some(report) = worktree_report {
        response["worktree"] = report;
    }
    Ok(Json(response))
}

/// Removes a saved session's file and its checkpoints.
fn drop_session(state: &AppState, id: Option<&str>) {
    let Some(id) = id else { return };
    if let Some(store) = state.store.clone() {
        let _ = store.remove(id);
    }
    if let Some(dir) = crate::session::checkpoint::session_dir(id) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[derive(Deserialize)]
struct ArchiveSession {
    archived: bool,
}

async fn archive_session(
    State(state): State<Shared>,
    Path(id): Path<String>,
    Json(req): Json<ArchiveSession>,
) -> ApiResult<Json<Value>> {
    let store = state
        .store
        .as_ref()
        .ok_or_else(|| bad_request("no session storage"))?;
    if req.archived
        && state
            .tasks
            .lock()
            .unwrap()
            .values()
            .any(|task| task.session_id().as_deref() == Some(id.as_str()) && task.is_active())
    {
        return Err(api_error(StatusCode::CONFLICT, "请先停止任务再归档会话"));
    }
    let cwd =
        std::env::current_dir().map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    store
        .set_archived(&cwd.to_string_lossy(), &id, req.archived)
        .map_err(bad_request)?;
    Ok(Json(json!({"id": id, "archived": req.archived})))
}

async fn delete_session(
    State(state): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let store = state
        .store
        .clone()
        .ok_or_else(|| bad_request("no home directory to find saved sessions in"))?;
    let deleted = delete_session_from(&state, store, &id).await?;
    Ok(Json(json!({"deleted": deleted})))
}

/// Deletes the saved conversation `id` from `store`. A finished task that
/// still holds the conversation goes with it, so it cannot save the
/// conversation again; a task that is still running must be stopped or
/// deleted first.
async fn delete_session_from(
    state: &Shared,
    store: crate::session::Store,
    id: &str,
) -> ApiResult<String> {
    let (meta, _) = store
        .load(id)
        .map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    let _change = state.session_changes.lock().await;
    let _lease = store
        .runtime()
        .map(|r| r.deletion_lease(&meta.id))
        .transpose()
        .map_err(|e| api_error(StatusCode::CONFLICT, format!("{e:#}")))?;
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
    store
        .remove(&meta.id)
        .map_err(|e| api_error(StatusCode::NOT_FOUND, format!("{e:#}")))?;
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
) -> ApiResult<Sse<impl Stream<Item = Result<Event, std::io::Error>>>> {
    let task = find_task(&state, id)?;
    let last_seen = headers
        .get("last-event-id")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<usize>().ok())
        .or(query.after);
    let from = last_seen.map_or(0, |n| n.saturating_add(1));
    // Only transcript viewers request thinking text. Filtering after the
    // cursor advances keeps the same sequence numbers for every client.
    let thinking = headers.get("x-harness-thinking").is_some_and(|v| v == "1");
    let stream = task
        .subscribe(from)
        .filter(move |item| {
            futures::future::ready(thinking || !matches!(item, Ok(e) if e.thinking))
        })
        .map(|item| {
            item.map(|event| {
                let frame = Event::default().data(&*event.data);
                if event.live {
                    frame
                } else {
                    frame.id(event.seq.to_string())
                }
            })
        });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[cfg(test)]
mod notification_tests {
    use super::*;

    #[test]
    fn desktop_notification_keeps_identity_and_truncates_body() {
        let body = "一".repeat(600);
        let payload = desktop_notification("completed", "s-1", "修复登录", 7, 3, None, &body);
        assert_eq!(payload["kind"], "completed");
        assert_eq!(payload["session_id"], "s-1");
        assert_eq!(payload["title"], "修复登录");
        assert_eq!(payload["task"], 7);
        assert_eq!(payload["turn"], 3);
        assert!(payload["question"].is_null());
        assert_eq!(payload["body"].as_str().unwrap().chars().count(), 500);
    }

    #[test]
    fn desktop_notification_keeps_question_id() {
        let payload = desktop_notification("permission", "s-2", "部署", 2, 1, Some(9), "bash");
        assert_eq!(payload["kind"], "permission");
        assert_eq!(payload["question"], 9);
        assert_eq!(payload["body"], "bash");
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;

    #[test]
    fn title_validation_trims_and_limits_unicode_chars() {
        assert_eq!(clean_session_title("  修复登录  ").unwrap(), "修复登录");
        assert_eq!(
            clean_session_title("一二三四五六七八九十一二三四五六七八九十").unwrap(),
            "一二三四五六七八九十一二三四五六七八九十"
        );
        assert!(clean_session_title("").is_err());
        assert!(clean_session_title("   ").is_err());
        // 21 Unicode characters, even though 21 chars are 21 chars not 3
        // bytes-per-char: the limit counts characters, not bytes.
        assert!(clean_session_title("一二三四五六七八九十一二三四五六七八九十一").is_err());
        assert!(clean_session_title("abcdefghijklmnopqrstu").is_err());
        // 20 English characters are allowed, as are 20 CJK characters.
        assert_eq!(
            clean_session_title("abcdefghijklmnopqrst").unwrap(),
            "abcdefghijklmnopqrst"
        );
        assert!(clean_session_title("ab\ncd").is_err());
    }

    #[test]
    fn generated_title_strips_quotes_punctuation_and_limits() {
        assert_eq!(clean_generated_title("\"修复登录\"").unwrap(), "修复登录");
        assert_eq!(
            clean_generated_title("「部署脚本」。\n").unwrap(),
            "部署脚本"
        );
        // A trailing period and spaces are stripped, and the line is trimmed.
        assert_eq!(clean_generated_title("Fix login.").unwrap(), "Fix login");
        assert_eq!(
            clean_generated_title("\n\n  `调试接口`  \n").unwrap(),
            "调试接口"
        );
        assert_eq!(clean_generated_title("**修复登录**：").unwrap(), "修复登录");
        // A longer reply is kept whole instead of being cut off.
        assert_eq!(
            clean_generated_title("这是一个超过二十个字符的很长很长的标题文字").unwrap(),
            "这是一个超过二十个字符的很长很长的标题文字"
        );
        assert!(clean_generated_title("   ").is_err());
        assert!(clean_generated_title("。。。").is_err());
    }
}
