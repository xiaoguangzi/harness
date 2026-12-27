//! MCP (Model Context Protocol) client support.
//!
//! Servers are declared under `mcpServers` in the settings file
//! (`settings.rs`), in the same shape as Claude Code's `.mcp.json`:
//!
//! ```json
//! {
//!   "mcpServers": {
//!     "fs":     { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
//!     "remote": { "type": "http", "url": "https://example.com/mcp",
//!                 "headers": { "Authorization": "Bearer ${API_TOKEN}" } }
//!   }
//! }
//! ```
//!
//! Each server's tools are exposed to the model as `mcp__<server>__<tool>`.
//! `${VAR}` and `${VAR:-default}` in any string are expanded from the
//! environment.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::{RunningService, ServiceError};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{ConfigureCommandExt, StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tools::{Tool, ToolOutput, ToolRegistry, spill};
use crate::util::checked_env;
pub mod oauth;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Per-server total startup budget, below Electron's twenty-second watchdog.
const DESKTOP_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
/// How long after a failed reconnect calls fail without trying again.
const RECONNECT_BACKOFF: Duration = Duration::from_secs(10);
const MAX_OUTPUT_BYTES: usize = 100_000;
/// Anthropic tool names must match `^[a-zA-Z0-9_-]{1,64}$`.
const MAX_TOOL_NAME: usize = 64;

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// `stdio` (default when `command` is set) or `http`.
    #[serde(rename = "type")]
    kind: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// The directory a stdio server runs in, if not the working directory.
    cwd: Option<String>,
    url: Option<String>,
    #[serde(default)]
    pub(crate) headers: BTreeMap<String, String>,
    /// Its tools are always sent in full, never deferred behind
    /// `tool_search`.
    #[serde(rename = "alwaysLoad", default)]
    always_load: bool,
    oauth: Option<oauth::Config>,
    oauth_resource: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(rename = "headersHelper")]
    headers_helper: Option<String>,
    enabled_tools: Option<Vec<String>>,
    #[serde(default)]
    disabled_tools: Vec<String>,
    #[serde(default)]
    tools: BTreeMap<String, ToolConfig>,
    #[serde(default)]
    default_tools_approval_mode: Approval,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
struct ToolConfig {
    approval_mode: Option<Approval>,
}

#[derive(Debug, Default, Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Approval {
    #[default]
    Auto,
    Prompt,
    Writes,
    Approve,
}

#[derive(Debug, PartialEq)]
enum Transport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

impl ServerConfig {
    /// The keys a server's configuration has; a plugin's server is read
    /// without the others it comes with.
    pub(crate) const FIELDS: &[&str] = &[
        "type",
        "command",
        "args",
        "env",
        "cwd",
        "url",
        "headers",
        "alwaysLoad",
        "oauth",
        "oauth_resource",
        "scopes",
        "headersHelper",
        "enabled_tools",
        "disabled_tools",
        "tools",
        "default_tools_approval_mode",
    ];

    /// Validates the transport and per-server options without connecting.
    pub fn validate(&self) -> Result<()> {
        self.transport()?;
        self.options()?;
        Ok(())
    }

    /// Checks the user-editable shape without expanding environment variables.
    pub fn validate_for_edit(&self) -> Result<()> {
        let kind =
            self.kind
                .as_deref()
                .unwrap_or(if self.url.is_some() { "http" } else { "stdio" });
        match kind {
            "stdio"
                if self
                    .command
                    .as_deref()
                    .is_some_and(|value| !value.is_empty()) =>
            {
                Ok(())
            }
            "http" | "streamable-http"
                if self.url.as_deref().is_some_and(|value| !value.is_empty()) =>
            {
                Ok(())
            }
            "stdio" => bail!("stdio server needs command"),
            "http" | "streamable-http" => bail!("http server needs url"),
            other => bail!("unsupported MCP transport type {other} (use stdio or http)"),
        }
    }

    fn enabled(&self, tool: &str) -> bool {
        let listed = |names: &Vec<String>| names.iter().any(|n| n == tool);
        self.enabled_tools.as_ref().is_none_or(listed) && !listed(&self.disabled_tools)
    }

    fn transport(&self) -> Result<Transport> {
        let kind =
            self.kind
                .as_deref()
                .unwrap_or(if self.url.is_some() { "http" } else { "stdio" });
        match kind {
            "stdio" => Ok(Transport::Stdio {
                command: checked_env(
                    self.command
                        .as_deref()
                        .context("stdio server needs `command`")?,
                )?,
                args: self
                    .args
                    .iter()
                    .map(|a| checked_env(a))
                    .collect::<Result<_>>()?,
                env: self
                    .env
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), checked_env(v)?)))
                    .collect::<Result<_>>()?,
                cwd: self.cwd.as_deref().map(checked_env).transpose()?,
            }),
            "http" | "streamable-http" => Ok(Transport::Http {
                url: checked_env(self.url.as_deref().context("http server needs `url`")?)?,
                headers: self
                    .headers
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), checked_env(v)?)))
                    .collect::<Result<_>>()?,
            }),
            other => bail!("unsupported MCP transport type `{other}` (use `stdio` or `http`)"),
        }
    }
}

type Service = RunningService<RoleClient, ClientConfig>;

/// A connection to one MCP server, opened again when it is lost (the
/// server exited, or an HTTP session expired).
pub struct Server {
    pub name: String,
    config: ServerConfig,
    service: std::sync::Mutex<Arc<Service>>,
    /// Held while reconnecting; when the last attempt failed.
    reconnecting: tokio::sync::Mutex<Option<Instant>>,
}

impl Server {
    async fn connect(name: &str, config: &ServerConfig) -> Result<Self> {
        let service = open(name, config, false).await?;
        Ok(Self {
            name: name.to_string(),
            config: config.clone(),
            service: std::sync::Mutex::new(Arc::new(service)),
            reconnecting: tokio::sync::Mutex::new(None),
        })
    }

    fn service(&self) -> Arc<Service> {
        self.service.lock().unwrap().clone()
    }

    /// Calls `tool`. A connection found closed is opened again first; one
    /// lost during the call is opened again too, but only a read-only
    /// call is repeated, since another may already have taken effect.
    async fn call(
        &self,
        tool: &str,
        arguments: serde_json::Map<String, Value>,
        read_only: bool,
    ) -> ToolOutput {
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let mut service = self.service();
        let mut reconnected = false;
        if service.is_closed() {
            service = match self.reconnect(&service).await {
                Ok(s) => s,
                Err(e) => return ToolOutput::error(e),
            };
            reconnected = true;
        }
        let result = loop {
            match tokio::time::timeout(CALL_TIMEOUT, service.call_tool(params.clone())).await {
                Ok(Ok(r)) => break r,
                Ok(Err(e @ (ServiceError::TransportClosed | ServiceError::TransportSend(_))))
                    if !reconnected =>
                {
                    let e = diagnostic(&self.name, &e);
                    match self.reconnect(&service).await {
                        Ok(s) if read_only => (service, reconnected) = (s, true),
                        Ok(_) => {
                            return ToolOutput::error(format!(
                                "MCP call failed: {e}. The connection to `{}` was lost and has been opened again; \
                                 the call was not repeated, as it may already have taken effect.",
                                self.name
                            ));
                        }
                        Err(re) => return ToolOutput::error(format!("MCP call failed: {e}; {re}")),
                    }
                }
                Ok(Err(e @ (ServiceError::TransportClosed | ServiceError::TransportSend(_)))) => {
                    let log = log_path(&self.name);
                    let e = diagnostic(&self.name, &e);
                    return ToolOutput::error(format!(
                        "MCP call failed: {e}; the server `{}` went away again (log: {})",
                        self.name,
                        log.display()
                    ));
                }
                Ok(Err(e)) => return ToolOutput::error(format!("MCP call failed: {e}")),
                Err(_) => return ToolOutput::error("MCP call timed out"),
            }
        };
        let content: Vec<Value> = result
            .content
            .iter()
            .filter_map(|c| serde_json::to_value(c).ok())
            .collect();
        let mut out = convert_content(&content);
        if content.is_empty()
            && let Some(structured) = &result.structured_content
        {
            out.content = structured.to_string();
        }
        out.content = spill::shorten(&out.content, MAX_OUTPUT_BYTES, "mcp");
        out.is_error = result.is_error.unwrap_or(false);
        // A script gets the data itself rather than text to parse.
        if !out.is_error {
            out.value = result.structured_content.map(Box::new);
        }
        out
    }

    /// Opens the connection again in place of `lost`, unless a concurrent
    /// call already did; after a failed attempt, not again for
    /// [`RECONNECT_BACKOFF`]. The tools stay as first listed.
    async fn reconnect(&self, lost: &Arc<Service>) -> Result<Arc<Service>, String> {
        let mut failed_at = self.reconnecting.lock().await;
        let current = self.service();
        if !Arc::ptr_eq(&current, lost) && !current.is_closed() {
            return Ok(current);
        }
        let log = log_path(&self.name);
        if let Some(at) = *failed_at
            && at.elapsed() < RECONNECT_BACKOFF
        {
            return Err(format!(
                "the MCP server `{}` is disconnected, and reconnecting failed {}s ago (log: {})",
                self.name,
                at.elapsed().as_secs(),
                log.display()
            ));
        }
        match open(&self.name, &self.config, true).await {
            Ok(service) => {
                let service = Arc::new(service);
                *self.service.lock().unwrap() = service.clone();
                *failed_at = None;
                Ok(service)
            }
            Err(e) => {
                *failed_at = Some(Instant::now());
                Err(format!(
                    "the MCP server `{}` disconnected, and reconnecting failed: {e:#} (log: {})",
                    self.name,
                    log.display()
                ))
            }
        }
    }
}

/// Starts or reaches the server and initializes the session. A stdio
/// server's log starts afresh unless `append` (when reconnecting, so the
/// reason it went away stays).
async fn open(name: &str, config: &ServerConfig, append: bool) -> Result<Service> {
    let info = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("harness", env!("CARGO_PKG_VERSION")),
    );
    let service = match config.transport()? {
        Transport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            // Server logs go to a file so they don't interleave with the REPL.
            let log = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(log_path(name))
                .context("creating MCP log file")?;
            let cmd = tokio::process::Command::new(&command).configure(|c| {
                c.args(&args).envs(&env);
                if let Some(cwd) = &cwd {
                    c.current_dir(cwd);
                }
                // Its own process group, so Ctrl-C in the terminal (which
                // interrupts a turn) doesn't reach the server.
                #[cfg(unix)]
                c.process_group(0);
            });
            let (transport, _) = TokioChildProcess::builder(cmd)
                .stderr(Stdio::from(log))
                .spawn()
                .with_context(|| format!("starting `{command}`"))?;
            tokio::time::timeout(CONNECT_TIMEOUT, info.serve(transport)).await
        }
        Transport::Http { url, mut headers } => {
            if let Some(helper) = &config.headers_helper {
                let mut cmd = tokio::process::Command::new("sh");
                cmd.arg("-c")
                    .arg(checked_env(helper)?)
                    .kill_on_drop(true)
                    .stdin(Stdio::null())
                    .stderr(Stdio::null());
                if let Some(dir) = &config.cwd {
                    cmd.current_dir(checked_env(dir)?);
                }
                let out = tokio::time::timeout(Duration::from_secs(10), cmd.output())
                    .await
                    .context("headersHelper timed out")??;
                if !out.status.success() {
                    bail!("headersHelper failed ({})", out.status);
                }
                let extra: BTreeMap<String, String> =
                    serde_json::from_slice(&out.stdout).map_err(|_| {
                        anyhow!("headersHelper must print a JSON object of string headers")
                    })?;
                for (name, value) in extra {
                    headers.retain(|k, _| !k.eq_ignore_ascii_case(&name));
                    headers.insert(name, value);
                }
            }
            let mut custom = HashMap::new();
            for (k, v) in &headers {
                custom.insert(
                    reqwest::header::HeaderName::try_from(k.as_str())
                        .with_context(|| format!("invalid header name `{k}`"))?,
                    reqwest::header::HeaderValue::try_from(v.as_str())
                        .with_context(|| format!("invalid value for header `{k}`"))?,
                );
            }
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let auth = oauth::client(
                name,
                &url,
                config,
                http.clone(),
                custom.contains_key(&reqwest::header::AUTHORIZATION),
            )
            .await?;
            let options = StreamableHttpClientTransportConfig::with_uri(url).custom_headers(custom);
            if let Some(auth) = auth {
                let transport = StreamableHttpClientTransport::with_client(auth, options);
                tokio::time::timeout(CONNECT_TIMEOUT, info.serve(transport)).await
            } else {
                let transport = StreamableHttpClientTransport::with_client(http, options);
                tokio::time::timeout(CONNECT_TIMEOUT, info.serve(transport)).await
            }
        }
    };
    service
        .map_err(|_| {
            anyhow!(
                "timed out after {}s during initialize",
                CONNECT_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| anyhow!("initialize failed: {}", diagnostic(name, &e)))
}

/// Transport errors include SDK internals and sometimes the entire URL
/// or challenge. Only return actionable categories to the UI and model.
fn diagnostic(name: &str, error: &dyn std::fmt::Display) -> String {
    let text = error.to_string().to_ascii_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|p| text.contains(p));
    if has(&[
        "auth required",
        "authrequired",
        "unauthorized",
        "401",
        "authorization required",
        "token expired",
    ]) {
        return format!(
            "sign-in required; run `harness mcp login {name}` or check the Authorization header"
        );
    }
    if has(&["403", "forbidden", "insufficient scope"]) {
        return "access denied; check permissions and scopes".into();
    }
    if let Some(code) = regex::Regex::new(r"\b[45][0-9]{2}\b").unwrap().find(&text) {
        return format!(
            "HTTP {} from server; check its address and configuration",
            code.as_str()
        );
    }
    if has(&["timed out", "timeout"]) {
        return "server timed out".into();
    }
    if has(&["certificate", "tls"]) {
        return "TLS connection failed; check the server certificate".into();
    }
    if has(&["connect", "dns", "send message", "transport"]) {
        return "could not reach the server; check the address and network".into();
    }
    "server closed the connection or returned an invalid MCP response".into()
}

pub fn log_path(server: &str) -> PathBuf {
    std::env::temp_dir().join(format!("harness-mcp-{}.log", sanitize(server)))
}

/// Converts MCP content blocks (as JSON) into tool output: text is joined,
/// supported images become Anthropic image blocks, anything else is
/// described in a placeholder line.
fn convert_content(content: &[Value]) -> ToolOutput {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for block in content {
        match block["type"].as_str().unwrap_or("") {
            "text" => texts.push(block["text"].as_str().unwrap_or("").to_string()),
            "image" => {
                let mime = block["mimeType"].as_str().unwrap_or("");
                if matches!(
                    mime,
                    "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                ) {
                    images.push(json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": mime, "data": block["data"]},
                    }));
                } else {
                    texts.push(format!("[image of unsupported type {mime} omitted]"));
                }
            }
            "resource" => {
                let r = &block["resource"];
                match r["text"].as_str() {
                    Some(t) => texts.push(t.to_string()),
                    None => texts.push(format!(
                        "[binary resource {} omitted]",
                        r["uri"].as_str().unwrap_or("?")
                    )),
                }
            }
            "resource_link" => texts.push(format!(
                "[resource link: {}]",
                block["uri"].as_str().unwrap_or("?")
            )),
            other => texts.push(format!("[{other} content omitted]")),
        }
    }
    let mut out = ToolOutput::ok(texts.join("\n"));
    out.images = images;
    out
}

/// Keeps `[A-Za-z0-9_-]`, replacing everything else with `_`.
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The name the model calls a server's tool by: `mcp__<server>__<tool>`.
/// One too long for the API is shortened from the server's end first (a
/// plugin's server is `plugin:<plugin>:<server>`, long before the tool
/// starts) and ends in a hash of the whole, so two tools of one server never
/// come out as the same name.
pub(crate) fn exposed_name(server: &str, tool: &str) -> String {
    let (server, tool) = (sanitize(server), sanitize(tool));
    let name = format!("mcp__{server}__{tool}");
    if name.len() <= MAX_TOOL_NAME {
        return name;
    }
    // FNV-1a: the name has to be the same in every run, for the prompt cache
    // and saved conversations.
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    let room = MAX_TOOL_NAME - "mcp____".len() - "_ffffff".len();
    let tool = &tool[..tool.len().min(room - server.len().min(16))];
    let server = &server[..server.len().min(room - tool.len())];
    format!("mcp__{server}__{tool}_{:06x}", hash & 0xff_ffff)
}

/// One MCP server tool, as seen by the model.
struct McpTool {
    server: Arc<Server>,
    tool: String,
    exposed: String,
    full: String,
    description: String,
    schema: Value,
    returns: String,
    read_only: bool,
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.exposed
    }

    fn full_name(&self) -> &str {
        &self.full
    }

    fn approval(&self) -> Approval {
        let config = &self.server.config;
        config
            .tools
            .get(&self.tool)
            .and_then(|tool| tool.approval_mode)
            .unwrap_or(config.default_tools_approval_mode)
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        self.schema.clone()
    }

    fn returns(&self) -> &str {
        &self.returns
    }

    fn eager_input_streaming(&self) -> bool {
        false
    }

    /// Trusts the server's `readOnlyHint`; unannotated tools count as writes.
    fn read_only(&self) -> bool {
        self.read_only
    }

    /// A server is the process's, not a working directory's: one that may
    /// change things keeps out the main agent's changes even when a worktree
    /// subagent calls it.
    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        if self.read_only {
            crate::tools::scheduling::Access::Concurrent
        } else {
            crate::tools::scheduling::Access::Startup
        }
    }

    fn deferred(&self) -> bool {
        !self.server.config.always_load
    }

    async fn run(&self, input: Value) -> ToolOutput {
        match input {
            Value::Object(args) => self.server.call(&self.tool, args, self.read_only).await,
            _ => ToolOutput::error("Invalid input: expected a JSON object"),
        }
    }
}

/// Startup result for one configured server.
#[derive(Clone)]
pub struct Status {
    pub name: String,
    pub outcome: Result<Vec<String>, String>,
    /// How long connecting and listing its tools took, or failing to.
    pub took: Duration,
}

/// A connected server with its tools and status, to carry over into the
/// next [`Manager`].
type Reused = (Arc<Server>, Vec<Arc<McpTool>>, Status);

/// Connected servers, kept alive for the session.
#[derive(Default)]
pub struct Manager {
    servers: Vec<Arc<Server>>,
    /// Their tools, for each tool set made.
    tools: Vec<Arc<McpTool>>,
    pub statuses: Vec<Status>,
}

impl Manager {
    /// Connects to every configured server concurrently and lists their
    /// tools. A server that fails to start is reported, not fatal.
    pub async fn start(configs: &BTreeMap<String, ServerConfig>) -> Self {
        Self::start_reusing(configs.clone(), BTreeMap::new()).await
    }

    /// [`Manager::start`], taking the servers in `reused` as they are.
    async fn start_reusing(
        configs: BTreeMap<String, ServerConfig>,
        reused: BTreeMap<String, Reused>,
    ) -> Self {
        Self::start_reusing_with_budget(configs, reused, None).await
    }

    /// An optional total per-server budget includes configuration helpers,
    /// initialize and every tools/list page. Failed servers retain a status.
    async fn start_reusing_with_budget(
        configs: BTreeMap<String, ServerConfig>,
        mut reused: BTreeMap<String, Reused>,
        budget: Option<Duration>,
    ) -> Self {
        let fresh = configs
            .iter()
            .filter(|(name, _)| !reused.contains_key(*name));
        let connections = futures::future::join_all(fresh.map(|(name, cfg)| async move {
            let started = Instant::now();
            let connection = async {
                let server = Server::connect(name, cfg).await?;
                // Every page counts: a server that keeps returning cursors
                // must not hold up startup either.
                let tools = tokio::time::timeout(CONNECT_TIMEOUT, server.service().list_all_tools())
                    .await
                    .map_err(|_| anyhow!("timed out after {}s listing tools", CONNECT_TIMEOUT.as_secs()))?
                    .map_err(|e| anyhow!("tools/list failed: {}", diagnostic(name, &e)))?;
                Ok::<_, anyhow::Error>((server, tools))
            };
            let connection = match budget {
                Some(budget) => tokio::time::timeout(budget, connection).await
                    .unwrap_or_else(|_| Err(anyhow!("desktop startup timed out after {} ms while connecting or listing tools", budget.as_millis()))),
                None => connection.await,
            };
            (name.clone(), (connection, started.elapsed()))
        }))
        .await;
        let mut connections: BTreeMap<String, _> = connections.into_iter().collect();

        let mut manager = Self::default();
        for name in configs.keys() {
            if let Some((server, tools, status)) = reused.remove(name) {
                manager.servers.push(server);
                manager.tools.extend(tools);
                manager.statuses.push(status);
                continue;
            }
            let Some((connection, took)) = connections.remove(name) else {
                continue;
            };
            let outcome = match connection {
                Ok((server, tools)) => {
                    let server = Arc::new(server);
                    let mut names = Vec::new();
                    for t in tools {
                        if !server.config.enabled(&t.name) {
                            continue;
                        }
                        let exposed = exposed_name(&server.name, &t.name);
                        let description = t.description.as_deref().unwrap_or("").to_string();
                        manager.tools.push(Arc::new(McpTool {
                            server: server.clone(),
                            tool: t.name.to_string(),
                            exposed: exposed.clone(),
                            full: format!("mcp__{}__{}", sanitize(&server.name), sanitize(&t.name)),
                            description: format!("[MCP server `{}`] {description}", server.name),
                            schema: Value::Object((*t.input_schema).clone()),
                            // One with an output schema must answer with
                            // structured content (see `Server::call`).
                            returns: t.output_schema.as_ref().map_or("string".into(), |schema| {
                                crate::tools::code::signature::type_of(&Value::Object(
                                    (**schema).clone(),
                                ))
                            }),
                            read_only: t
                                .annotations
                                .as_ref()
                                .and_then(|a| a.read_only_hint)
                                .unwrap_or(false),
                        }));
                        names.push(exposed);
                    }
                    manager.servers.push(server);
                    Ok(names)
                }
                Err(e) => Err(format!("{e:#}")),
            };
            manager.statuses.push(Status {
                name: name.clone(),
                outcome,
                took,
            });
        }
        manager
    }

    /// The server `name` with its tools, if it is connected with `config`.
    fn reusable(&self, name: &str, config: &ServerConfig) -> Option<Reused> {
        let server = self
            .servers
            .iter()
            .find(|s| s.name == name && s.config == *config && !s.service().is_closed())?;
        let tools = self
            .tools
            .iter()
            .filter(|t| Arc::ptr_eq(&t.server, server))
            .cloned()
            .collect();
        let status = self.statuses.iter().find(|s| s.name == name)?.clone();
        Some((server.clone(), tools, status))
    }

    /// Keep healthy, unchanged desktop connections across extension edits.
    pub async fn refresh_desktop(&self, configs: BTreeMap<String, ServerConfig>) -> Self {
        let reused = configs
            .iter()
            .filter_map(|(name, cfg)| self.reusable(name, cfg).map(|r| (name.clone(), r)))
            .collect();
        Self::start_reusing_with_budget(configs, reused, Some(DESKTOP_CONNECT_TIMEOUT)).await
    }

    /// Adds the servers' tools to `registry`.
    pub fn register(&self, registry: &mut ToolRegistry) {
        for tool in &self.tools {
            registry.register_arc(tool.clone());
        }
    }

    /// Closes every connection and waits for stdio servers to exit. Call it
    /// after the tool registries are dropped: a server still referenced by a
    /// registered tool, or carried over into another manager, is left open.
    pub async fn shutdown(self) {
        drop(self.tools);
        for server in self.servers {
            if let Ok(server) = Arc::try_unwrap(server)
                && let Ok(service) = Arc::try_unwrap(server.service.into_inner().unwrap())
            {
                let _ = service.cancel().await;
            }
        }
    }
}

/// MCP servers connecting in the background, or connected.
pub enum Servers {
    Connecting {
        configured: usize,
        task: tokio::task::JoinHandle<Manager>,
    },
    Connected(Manager),
}

impl Default for Servers {
    fn default() -> Self {
        Self::Connected(Manager::default())
    }
}

impl Servers {
    /// Starts connecting to `configs` in the background. A server one of
    /// `reuse` has connected with the same config is taken over instead.
    pub fn connect(configs: &BTreeMap<String, ServerConfig>, reuse: &[&Manager]) -> Self {
        if configs.is_empty() {
            return Self::default();
        }
        let reused = configs
            .iter()
            .filter_map(|(name, cfg)| {
                reuse
                    .iter()
                    .find_map(|m| m.reusable(name, cfg))
                    .map(|r| (name.clone(), r))
            })
            .collect();
        let task = tokio::spawn(Manager::start_reusing(configs.clone(), reused));
        Self::Connecting {
            configured: configs.len(),
            task,
        }
    }

    /// Desktop startup has one total budget per server, so a stalled MCP
    /// initialization or tools/list cannot prevent the app from opening.
    /// rmcp cancels a dropped running service and kills dropped stdio child
    /// transports. A timeout therefore cleans up instead of detaching work.
    pub fn connect_desktop(configs: &BTreeMap<String, ServerConfig>) -> Self {
        if configs.is_empty() {
            return Self::default();
        }
        let task = tokio::spawn(Manager::start_reusing_with_budget(
            configs.clone(),
            BTreeMap::new(),
            Some(DESKTOP_CONNECT_TIMEOUT),
        ));
        Self::Connecting {
            configured: configs.len(),
            task,
        }
    }

    /// Waits for the connections to finish.
    pub async fn wait(&mut self) -> &Manager {
        if let Self::Connecting { task, .. } = self {
            let manager = task.await.unwrap_or_default();
            *self = Self::Connected(manager);
        }
        match self {
            Self::Connected(manager) => manager,
            Self::Connecting { .. } => unreachable!("just connected"),
        }
    }

    pub fn connected(&self) -> Option<&Manager> {
        match self {
            Self::Connected(manager) => Some(manager),
            Self::Connecting { .. } => None,
        }
    }

    /// How many servers are configured.
    pub fn configured(&self) -> usize {
        match self {
            Self::Connected(manager) => manager.statuses.len(),
            Self::Connecting { configured, .. } => *configured,
        }
    }

    /// Closes the connections, or stops connecting (which stops the stdio
    /// servers started so far).
    pub async fn shutdown(self) {
        match self {
            Self::Connected(manager) => manager.shutdown().await,
            Self::Connecting { task, .. } => task.abort(),
        }
    }
}
