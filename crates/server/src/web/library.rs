//! Desktop library and live extension changes.
use super::*;
use crate::extensions::{mcp, skills};

pub(super) async fn get_extensions(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let active = state.extensions().active.ok_or_else(|| {
        api_error(
            StatusCode::NOT_FOUND,
            "desktop capability settings are unavailable",
        )
    })?;
    let settings = Settings::load().map_err(bad_request)?;
    let config = settings.desktop_config();
    Ok(Json(json!({
        "config": config,
        "active": active,
        "restart_required": config.chrome != active.chrome || config.subagents != active.subagents
            || config.full_access != active.full_access || config.tool_mode != active.tool_mode,
        "reload_required": config.skills != active.skills
            || config.plugins != active.plugins || config.mcp != active.mcp,
        "disabled_mcp": settings.desktop_disabled_mcp_servers,
    })))
}

pub(super) async fn save_extensions(
    State(state): State<Shared>,
    Json(config): Json<Map<String, Value>>,
) -> ApiResult<Json<Value>> {
    settings::edit(|root| {
        // Settings::edit validates the merged desktop object before writing.
        settings::object(root, "desktop").extend(config);
        Ok(())
    })
    .map_err(bad_request)?;
    get_extensions(State(state)).await
}

#[derive(Deserialize)]
pub(super) struct McpServerChange {
    name: String,
    config: Value,
    #[serde(default)]
    create: bool,
}

#[derive(Deserialize)]
pub(super) struct McpServerImport {
    servers: BTreeMap<String, Value>,
    /// The desktop lists the conflicts the user explicitly accepted.
    /// Older API clients omit this and keep their existing upsert behavior.
    replace: Option<Vec<String>>,
}

fn check_mcp_name(name: &str) -> ApiResult<()> {
    if !valid_config_name(name) || matches!(name, "." | "..") {
        return Err(bad_request("invalid MCP server name"));
    }
    Ok(())
}

fn check_mcp_config(config: &Value) -> ApiResult<()> {
    if !config.is_object() {
        return Err(bad_request("MCP server config must be a JSON object"));
    }
    let parsed: crate::extensions::mcp::ServerConfig = serde_json::from_value(config.clone())
        .map_err(|e| bad_request(format!("invalid MCP server configuration: {e}")))?;
    parsed
        .validate_for_edit()
        .map_err(|e| bad_request(format!("invalid MCP server configuration: {e:#}")))?;
    Ok(())
}

pub(super) async fn list_mcp_servers() -> ApiResult<Json<Value>> {
    let settings = Settings::load().map_err(|e| bad_request(format!("{e:#}")))?;
    let servers = settings
        .mcp_servers
        .into_iter()
        .map(|(name, config)| json!({"name": name, "config": config}))
        .collect::<Vec<_>>();
    Ok(Json(json!({"servers": servers})))
}

pub(super) async fn save_mcp_server(Json(req): Json<McpServerChange>) -> ApiResult<Json<Value>> {
    let name = req.name.trim();
    check_mcp_name(name)?;
    check_mcp_config(&req.config)?;
    settings::edit(|root| {
        let servers = settings::object(root, "mcpServers");
        if req.create && servers.contains_key(name) {
            bail!("MCP 服务「{name}」已存在，请选择编辑");
        }
        servers.insert(name.to_owned(), req.config.clone());
        Ok(())
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(
        json!({"server": {"name": name, "config": req.config}, "reload_required": true}),
    ))
}

pub(super) async fn import_mcp_servers(Json(req): Json<McpServerImport>) -> ApiResult<Json<Value>> {
    if req.servers.is_empty() {
        return Err(bad_request("no MCP servers to import"));
    }
    for (name, config) in &req.servers {
        check_mcp_name(name.trim())?;
        check_mcp_config(config)?;
    }
    let count = req.servers.len();
    settings::edit(|root| {
        let servers = settings::object(root, "mcpServers");
        for (name, config) in &req.servers {
            let name = name.trim();
            if servers.contains_key(name)
                && req
                    .replace
                    .as_ref()
                    .is_some_and(|ids| !ids.iter().any(|id| id == name))
            {
                bail!("服务「{name}」已存在，请刷新并确认覆盖");
            }
            servers.insert(name.to_owned(), config.clone());
        }
        Ok(())
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    Ok(Json(json!({"imported": count, "reload_required": true})))
}

pub(super) async fn delete_mcp_server(Path(name): Path<String>) -> ApiResult<Json<Value>> {
    check_mcp_name(&name)?;
    let deleted = settings::edit(|root| {
        let Some(servers) = root.get_mut("mcpServers").and_then(Value::as_object_mut) else {
            return Ok(false);
        };
        let deleted = servers.remove(&name).is_some();
        if deleted {
            clear_override(root, "desktopDisabledMcpServers", &name);
        }
        Ok(deleted)
    })
    .map_err(|e| bad_request(format!("{e:#}")))?;
    if !deleted {
        return Err(api_error(StatusCode::NOT_FOUND, "no such MCP server"));
    }
    Ok(Json(
        json!({"deleted": true, "name": name, "reload_required": true}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Target {
    Skills,
    Plugins,
    Mcp,
    Skill,
    Server,
}

#[derive(Deserialize)]
pub(super) struct Switch {
    target: Target,
    enabled: bool,
    name: Option<String>,
}

fn clear_override(root: &mut Map<String, Value>, key: &str, name: &str) {
    if let Some(items) = root.get_mut(key).and_then(Value::as_array_mut) {
        items.retain(|value| value != name);
        if items.is_empty() {
            root.remove(key);
        }
    }
}

/// Patch just the selected preference under the settings file lock. Other
/// open projects may have changed unrelated preferences since the last GET.
pub(super) async fn switch_extension(
    State(_state): State<Shared>,
    Json(change): Json<Switch>,
) -> ApiResult<Json<Value>> {
    settings::edit(|root| {
        let flag = match change.target {
            Target::Skills => "skills",
            Target::Plugins => "plugins",
            Target::Mcp => "mcp",
            Target::Skill | Target::Server => {
                let name = change
                    .name
                    .filter(|s| !s.is_empty())
                    .context("missing name")?;
                let key = match change.target {
                    Target::Skill => "desktopDisabledSkills",
                    _ => "desktopDisabledMcpServers",
                };
                clear_override(root, key, &name);
                if !change.enabled {
                    root.entry(key)
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .context("expected an array")?
                        .push(json!(name));
                }
                return Ok(());
            }
        };
        settings::object(root, "desktop").insert(flag.into(), json!(change.enabled));
        Ok(())
    })
    .map_err(bad_request)?;
    Ok(Json(json!({"reload_required":true})))
}

#[derive(Deserialize)]
pub(super) struct Upload {
    text: String,
}

/// Accept only standalone SKILL.md files. The parsed name determines a new
/// directory under the user skill root, never a caller-selected path.
pub(super) async fn add_skill(
    State(state): State<Shared>,
    Json(upload): Json<Upload>,
) -> ApiResult<Json<Value>> {
    let name = skills::standalone_name(&upload.text).map_err(bad_request)?;
    let current = state.extensions();
    if current
        .skills
        .iter()
        .chain(current.disabled_skills.iter())
        .any(|s| s.name == name)
    {
        return Err(bad_request(format!("技能「{name}」已存在")));
    }
    let root = crate::util::harness_home()
        .ok_or_else(|| bad_request("missing home directory"))?
        .join("skills");
    std::fs::create_dir_all(&root).map_err(bad_request)?;
    let dir = root.join(&name);
    std::fs::create_dir(&dir).map_err(|e| bad_request(format!("无法创建技能「{name}」：{e}")))?;
    if let Err(error) = settings::write_private(&dir.join("SKILL.md"), &upload.text) {
        let _ = std::fs::remove_dir(dir);
        return Err(bad_request(error));
    }
    Ok(Json(json!({"name":name})))
}

pub(crate) fn mcp_statuses<'a>(statuses: impl Iterator<Item = &'a mcp::Status>) -> Value {
    Value::Array(
        statuses
            .map(|s| {
                let connect_ms = s.took.as_millis() as u64;
                match &s.outcome {
                    Ok(tools) => json!({"name": s.name, "tools": tools, "connect_ms": connect_ms}),
                    Err(e) => json!({"name": s.name, "error": e, "connect_ms": connect_ms}),
                }
            })
            .collect(),
    )
}

/// Only extension opt-ins change live. Permission, subagent and tool-mode
/// settings keep their startup values even when saved in the same file.
pub(super) async fn reload_extensions(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let _guard = state.reload_lock.lock().await;
    let mut active = state.desktop_config;
    let settings = Settings::load().map_err(bad_request)?;
    active.skills = settings.desktop.skills;
    active.plugins = settings.desktop.plugins;
    active.mcp = settings.desktop.mcp;
    crate::tools::bash::hide_env(settings.credential_vars());
    let ext = tokio::task::block_in_place(|| {
        harness_core::setup::Extensions::desktop_with(&settings, &active)
    });
    let current = state.extensions();
    let manager = current
        .desktop_mcp
        .connected()
        .expect("desktop startup waits for MCP")
        .refresh_desktop(settings.desktop_mcp())
        .await;
    let mut base_tools = current.base_tools.clone();
    base_tools.retain(|t| t.name() != "skill" && !t.name().starts_with("mcp__"));
    let skill_tool = skills::SkillTool::new(&ext.skills, state.forks.clone());
    if !skill_tool.is_empty() {
        base_tools.register(skill_tool);
    }
    manager.register(&mut base_tools);
    base_tools.renew_code();
    let next = Arc::new(ExtensionState {
        active: Some(active),
        base_tools,
        skills: ext.skills,
        disabled_skills: ext.disabled_skills,
        agent_defs: ext.agent_defs,
        mcp: mcp_statuses(manager.statuses.iter()),
        desktop_mcp: mcp::Servers::Connected(manager),
        plugins: ext.plugins.to_json(),
    });
    *state.extensions.write().unwrap() = next.clone();
    let client = state
        .live
        .read()
        .unwrap()
        .model
        .as_ref()
        .map(|(client, _)| client.clone())
        .map_err(Clone::clone);
    let live = build_live(&next, &state.reporter, &state.forks, client);
    *state.live.write().unwrap() = live;
    let (refreshed, busy) = refresh_tasks(&state, None);
    let info = info(State(state.clone())).await.0;
    Ok(Json(json!({
        "info": info, "warnings": ext.warnings,
        "tasks_refreshed": refreshed, "tasks_busy": busy,
    })))
}
