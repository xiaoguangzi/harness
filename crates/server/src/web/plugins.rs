//! The plugin management endpoints: what the CLI's `harness plugin …` does,
//! for the desktop app and the browser console. They act on the settings
//! file through [`crate::extensions::plugins::manage`], collecting a
//! plugin's settings answers from the request instead of asking; the
//! desktop reloads the extension snapshot after changes.
//!
//! Fetching a marketplace clones git repositories, so every call runs off
//! the async runtime.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{ApiResult, api_error, bad_request};
use crate::extensions::plugins::manage;

fn manager() -> manage::Manager {
    manage::Manager::new()
}

/// Runs a manager call on a blocking thread, mapping its error to a bad
/// request the way the CLI prints it.
async fn blocking<T, F>(f: F) -> ApiResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the task failed: {e}"),
            )
        })?
        .map_err(|e| bad_request(format!("{e:#}")))
}

/// The installed plugins, each with what it adds or why it failed and its
/// settings — a sensitive answer's value never leaves, only that it is set.
/// The runtime status of the currently loaded plugins is attached on top.
pub(super) async fn list_plugins(State(state): State<super::Shared>) -> ApiResult<Json<Value>> {
    let plugins = blocking(|| manager().installed_json()).await?;
    let plugins: Vec<Value> = plugins
        .into_iter()
        .map(|mut plugin| {
            let id = plugin["id"].as_str().unwrap_or_default().to_string();
            let loaded = state.loaded_plugin(&id);
            plugin["loaded"] = json!(loaded.is_some());
            if let Some(runtime) = loaded {
                plugin["restricted"] = runtime["restricted"].clone();
                plugin["runtime"] = json!({
                    "parts": runtime["parts"],
                    "warnings": runtime["warnings"],
                    "error": runtime["error"],
                });
            }
            plugin
        })
        .collect();
    Ok(Json(json!({"plugins": plugins})))
}

/// The marketplaces the harness knows.
pub(super) async fn list_marketplaces() -> ApiResult<Json<Value>> {
    let marketplaces = blocking(|| manager().marketplaces_json()).await?;
    Ok(Json(json!({"marketplaces": marketplaces})))
}

/// Request a single catalog on desktop. Omission preserves the web console API.
#[derive(Deserialize)]
pub(super) struct CatalogQuery {
    market: Option<String>,
}

pub(super) async fn list_available(Query(query): Query<CatalogQuery>) -> ApiResult<Json<Value>> {
    let marketplaces = blocking(move || match query.market {
        Some(name) => manager().available_for(&name).map(|catalog| vec![catalog]),
        None => manager().available_json(),
    })
    .await?;
    Ok(Json(json!({"marketplaces": marketplaces})))
}

#[derive(Deserialize)]
pub(super) struct IdQuery {
    id: String,
}

/// One plugin's detail, fetched from its marketplace: what installing it
/// would add and the settings it asks for.
pub(super) async fn plugin_details(Query(query): Query<IdQuery>) -> ApiResult<Json<Value>> {
    let id = query.id.clone();
    let details = blocking(move || manager().details_json(&id)).await?;
    Ok(Json(details))
}

#[derive(Deserialize)]
pub(super) struct InstallBody {
    id: String,
    /// The answers to the plugin's settings, by key; the sensitive ones go
    /// to `~/.harness/plugins/secrets.json`.
    #[serde(default)]
    options: Map<String, Value>,
    #[serde(default)]
    secrets: Map<String, Value>,
}

/// Fetches plugin `<plugin>@<marketplace>`, saves the answers it brings and
/// enables it.
pub(super) async fn install_plugin(Json(body): Json<InstallBody>) -> ApiResult<Json<Value>> {
    let lines = blocking(move || {
        manager().install(&body.id, (&body.options, &body.secrets), &mut manage::NoAsk)
    })
    .await?;
    Ok(Json(json!({"lines": lines})))
}

#[derive(Deserialize)]
pub(super) struct UninstallBody {
    id: String,
    /// Keeps the plugin's data directory.
    #[serde(default)]
    keep_data: bool,
}

pub(super) async fn uninstall_plugin(Json(body): Json<UninstallBody>) -> ApiResult<Json<Value>> {
    let lines = blocking(move || manager().uninstall(&body.id, body.keep_data)).await?;
    Ok(Json(json!({"lines": lines})))
}

#[derive(Deserialize)]
pub(super) struct SwitchBody {
    id: String,
    enabled: bool,
}

/// Turns an installed plugin on or off, keeping it installed.
pub(super) async fn set_plugin_enabled(Json(body): Json<SwitchBody>) -> ApiResult<Json<Value>> {
    let lines = blocking(move || manager().switch(&body.id, body.enabled)).await?;
    Ok(Json(json!({"lines": lines})))
}

/// Answers a plugin's settings again, from the request.
pub(super) async fn configure_plugin(Json(body): Json<InstallBody>) -> ApiResult<Json<Value>> {
    let lines = blocking(move || {
        manager().configure(&body.id, (&body.options, &body.secrets), &mut manage::NoAsk)
    })
    .await?;
    Ok(Json(json!({"lines": lines})))
}

/// Fetches the latest version of every plugin and marketplace.
pub(super) async fn update_plugins() -> ApiResult<Json<Value>> {
    let lines = blocking(|| manager().update()).await?;
    Ok(Json(json!({"lines": lines})))
}

#[derive(Deserialize)]
pub(super) struct MarketplaceAddBody {
    /// `owner/repo`, a git URL (`#ref` picks a branch or tag), a directory
    /// or a marketplace.json.
    source: String,
    #[serde(default)]
    auto_update: bool,
}

pub(super) async fn add_marketplace(
    Json(body): Json<MarketplaceAddBody>,
) -> ApiResult<Json<Value>> {
    let lines = blocking(move || manager().add_marketplace(&body.source, body.auto_update)).await?;
    Ok(Json(json!({"lines": lines})))
}

#[derive(Deserialize)]
pub(super) struct MarketplaceRemoveBody {
    name: String,
}

/// Removes a marketplace, and the plugins installed from it.
pub(super) async fn remove_marketplace(
    Json(body): Json<MarketplaceRemoveBody>,
) -> ApiResult<Json<Value>> {
    let lines = blocking(move || manager().remove_marketplace(&body.name)).await?;
    Ok(Json(json!({"lines": lines})))
}
