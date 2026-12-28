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
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use futures::future::BoxFuture;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams,
    ClientCapabilities, ClientConfig, ClientRequest, CreateTaskResult, ExtensionCapabilities,
    GetTaskParams, GetTaskResult, Implementation, ServerResult, TASKS_EXTENSION_ID, TaskPayload,
};
use rmcp::service::{PeerRequestOptions, RequestHandle, RunningService, ServiceError};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{ConfigureCommandExt, StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::agent::Inbox;
use crate::runtime::Runtime;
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
/// Reports are cut to this many bytes in inbox notifications.
const MAX_EVENT_REPORT_BYTES: usize = 20_000;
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
    ///
    /// A server supporting the MCP tasks extension (SEP-2663) may answer
    /// with a task instead of a result. A read-only call then polls inline
    /// and stays cancellable; a write inside a conversation is handed to
    /// that conversation's [`Tasks`] table so it no longer blocks the turn.
    /// `guard` is the call's resource ownership: it moves into the task and
    /// stays held while the server-side work may still change things.
    async fn call(
        self: &Arc<Self>,
        tool: &str,
        arguments: serde_json::Map<String, Value>,
        read_only: bool,
        guard: Option<crate::tools::scheduling::Guard>,
    ) -> ToolOutput {
        // The same request future moves to the runtime on a script yield
        // or hard stop. A write is never reissued to obtain a handle.
        let (result, guard) = if !read_only && let Some(runtime) = crate::runtime::current() {
            let connection = self.clone();
            let name = tool.to_owned();
            let mut write = PendingWrite {
                ticket: crate::runtime::ticket(),
                server: self.clone(),
                tool: tool.to_owned(),
                runtime,
                guard,
                future: Some(Box::pin(async move {
                    connection.call_once(&name, arguments, false).await
                })),
            };
            let result = tokio::select! {
                biased;
                result = write.future.as_mut().unwrap() => result,
                _ = async {
                    tokio::select! {
                        _ = crate::runtime::yield_requested() => {},
                        _ = crate::runtime::cancelled() => {},
                    }
                }, if spill::for_script() => {
                    let task = write.detach();
                    return ToolOutput::error(format!(
                        "The admitted MCP write continues as {}. Do not repeat it. Use wait_tasks for its result.", task.id
                    ));
                }
            };
            write.future = None;
            (result, write.guard.take())
        } else {
            (self.call_once(tool, arguments, read_only).await, guard)
        };
        match result {
            Ok(CallToolResponse::Complete(result)) => convert_result(result),
            Ok(CallToolResponse::InputRequired(_)) => ToolOutput::error(
                "MCP call needs input from the client (elicitation or sampling), which this harness does \
                 not provide; the call was not completed.",
            ),
            Ok(CallToolResponse::Task(created)) => {
                if read_only {
                    self.await_read_task(created).await
                } else {
                    self.start_task(tool, created, guard).await
                }
            }
            Ok(_) => ToolOutput::error("Unexpected response to an MCP tool call."),
            Err(e) => ToolOutput::error(e),
        }
    }

    /// One `tools/call` exchange: reconnects first when the connection is
    /// closed, and after a transport drop retries once, for a read-only
    /// call only.
    ///
    /// The pending request is held in a [`PendingCall`]: when the wait is
    /// abandoned (a read-only call cancelled on steer, or a call that timed
    /// out), `notifications/cancelled` goes to the server and the pending
    /// responder is dropped. Dropping rmcp's response future alone does
    /// neither, since its request handle has no `Drop`: the server would
    /// keep working and the answer would only be discarded when it finally
    /// arrives or the connection closes. A read-only server task is
    /// cancelled with `tasks/cancel` instead (see [`Server::await_read_task`]).
    async fn call_once(
        &self,
        tool: &str,
        arguments: serde_json::Map<String, Value>,
        read_only: bool,
    ) -> Result<CallToolResponse, String> {
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let mut service = self.service();
        let mut reconnected = false;
        if service.is_closed() {
            service = self.reconnect(&service).await?;
            reconnected = true;
        }
        loop {
            let request = ClientRequest::CallToolRequest(CallToolRequest::new(params.clone()));
            let sent = tokio::time::timeout(
                CALL_TIMEOUT,
                service
                    .peer()
                    .send_cancellable_request(request, PeerRequestOptions::no_options()),
            )
            .await;
            let mut pending = match sent {
                Ok(Ok(handle)) => PendingCall::new(handle),
                Ok(Err(e)) => {
                    self.recover_call(e, read_only, &mut service, &mut reconnected)
                        .await?;
                    continue;
                }
                Err(_) => return Err("MCP call timed out".into()),
            };
            match tokio::time::timeout(CALL_TIMEOUT, pending.response()).await {
                Ok(Ok(result)) => {
                    pending.done();
                    return tool_response(result).map_err(|e| format!("MCP call failed: {e}"));
                }
                Ok(Err(e)) => {
                    pending.done();
                    self.recover_call(e, read_only, &mut service, &mut reconnected)
                        .await?;
                }
                Err(_) => {
                    pending.cancel("request timeout");
                    return Err("MCP call timed out".into());
                }
            }
        }
    }

    /// Decides what to do after a transport error during `tools/call`: opens
    /// the connection again when it was not opened for this call, and retries
    /// only a read-only call, since another may already have taken effect.
    /// Returns `Ok(())` when the call should be sent again.
    async fn recover_call(
        &self,
        error: ServiceError,
        read_only: bool,
        service: &mut Arc<Service>,
        reconnected: &mut bool,
    ) -> Result<(), String> {
        let e = diagnostic(&self.name, &error);
        match error {
            ServiceError::TransportClosed | ServiceError::TransportSend(_) if !*reconnected => {
                match self.reconnect(service).await {
                    Ok(s) if read_only => {
                        *service = s;
                        *reconnected = true;
                        Ok(())
                    }
                    Ok(_) => Err(format!(
                        "MCP call failed: {e}. The connection to `{}` was lost and has been opened \
                         again; the call was not repeated, as it may already have taken effect.",
                        self.name
                    )),
                    Err(re) => Err(format!("MCP call failed: {e}; {re}")),
                }
            }
            ServiceError::TransportClosed | ServiceError::TransportSend(_) => Err(format!(
                "MCP call failed: {e}; the server `{}` went away again (log: {})",
                self.name,
                log_path(&self.name).display()
            )),
            other => Err(format!("MCP call failed: {other}")),
        }
    }

    /// `tasks/get`: the current state of a server task. Safe to repeat, so
    /// it reconnects and retries once when the transport drops.
    async fn task_status(&self, task_id: &str) -> Result<GetTaskResult, String> {
        let params = GetTaskParams::new(task_id.to_string());
        let mut service = self.service();
        let mut reconnected = false;
        if service.is_closed() {
            service = self.reconnect(&service).await?;
            reconnected = true;
        }
        loop {
            match tokio::time::timeout(CALL_TIMEOUT, service.peer().get_task(params.clone())).await
            {
                Ok(Ok(result)) => return Ok(result),
                Ok(Err(e @ (ServiceError::TransportClosed | ServiceError::TransportSend(_))))
                    if !reconnected =>
                {
                    service = self.reconnect(&service).await.map_err(|re| {
                        format!("tasks/get failed: {}; {re}", diagnostic(&self.name, &e))
                    })?;
                    reconnected = true;
                }
                Ok(Err(e)) => {
                    return Err(format!("tasks/get failed: {}", diagnostic(&self.name, &e)));
                }
                Err(_) => return Err("tasks/get timed out".into()),
            }
        }
    }

    /// `tasks/cancel`: asks the server to stop a task. Cancellation is
    /// cooperative; the outcome is read with `tasks/get` or a local stop.
    async fn cancel_task(&self, task_id: &str) -> Result<(), String> {
        let mut service = self.service();
        if service.is_closed() {
            service = self.reconnect(&service).await?;
        }
        let params = CancelTaskParams::new(task_id.to_string());
        match tokio::time::timeout(CALL_TIMEOUT, service.peer().cancel_task(params)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(format!(
                "tasks/cancel failed: {}",
                diagnostic(&self.name, &e)
            )),
            Err(_) => Err("tasks/cancel timed out".into()),
        }
    }

    /// A managed write outlives its conversation if necessary: losing a
    /// poll or acknowledging tasks/cancel is not proof that the writer
    /// stopped. Only a matching terminal tasks/get releases its lease.
    async fn await_task(
        &self,
        task_id: &str,
        poll_ms: Option<u64>,
        deadline: Option<Instant>,
        managed: Option<&Arc<Task>>,
    ) -> TaskOutcome {
        let mut interval = poll_interval(poll_ms);
        let mut failures = 0u32;
        loop {
            if let Some(deadline) = deadline
                && Instant::now() >= deadline
            {
                let _ = self.cancel_task(task_id).await;
                return TaskOutcome::new(
                    Phase::Failed,
                    format!(
                        "MCP task on server `{}` did not finish in time; the server was asked to cancel it.",
                        self.name
                    ),
                );
            }
            if let Some(task) = managed {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {},
                    _ = task.check_now.notified() => {},
                }
            } else {
                tokio::time::sleep(interval).await;
            }
            let status = match self.task_status(task_id).await.and_then(|result| {
                if result.task.task.task_id == task_id {
                    Ok(result)
                } else {
                    Err("tasks/get returned a different task id".into())
                }
            }) {
                Ok(status) => status,
                Err(e) => {
                    if let Some(task) = managed {
                        task.uncertain(format!("Remote status unknown ({e}). Retaining the write lease and retrying tasks/get."));
                        failures = (failures + 1).min(6);
                        interval = Duration::from_millis(250 << failures);
                        continue;
                    }
                    return TaskOutcome::new(
                        Phase::Failed,
                        format!("MCP task on server `{}` could not be read: {e}", self.name),
                    );
                }
            };
            if failures != 0 {
                interval = poll_interval(poll_ms);
                failures = 0;
            }
            if let Some(task) = managed
                && !status.task.task.status.is_terminal()
            {
                task.observed(status.task.task.status_message.clone());
            }
            if let Some(ms) = status.task.task.poll_interval_ms {
                interval = poll_interval(Some(ms));
            }
            match status.task.payload {
                TaskPayload::Working => {}
                TaskPayload::Completed { result } => {
                    let output = convert_result_json(result);
                    let phase = if output.is_error {
                        Phase::Failed
                    } else {
                        Phase::Completed
                    };
                    return TaskOutcome {
                        phase,
                        output: Some(output),
                        message: None,
                    };
                }
                TaskPayload::Failed { error } => {
                    let message = error
                        .get("message")
                        .and_then(|m| m.as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| Value::Object(error).to_string());
                    return TaskOutcome::new(
                        Phase::Failed,
                        format!("MCP task on server `{}` failed: {message}", self.name),
                    );
                }
                TaskPayload::Cancelled => {
                    return TaskOutcome::new(
                        Phase::Stopped,
                        format!("The server cancelled the MCP task on `{}`.", self.name),
                    );
                }
                TaskPayload::InputRequired { .. } => {
                    if let Some(task) = managed {
                        task.request_cancel();
                        continue;
                    }
                    let _ = self.cancel_task(task_id).await;
                    return TaskOutcome::new(
                        Phase::Failed,
                        format!(
                            "The MCP task on `{}` needs input from the client (elicitation or sampling), \
                             which this harness does not provide; the server was asked to cancel it.",
                            self.name
                        ),
                    );
                }
                _ => {}
            }
        }
    }

    /// Polls a read-only server task inline. Read-only calls keep their
    /// Cancel-on-steer policy: if the call is abandoned, the server is asked
    /// to cancel the task.
    async fn await_read_task(self: &Arc<Self>, created: CreateTaskResult) -> ToolOutput {
        struct CancelOnDrop {
            server: Arc<Server>,
            task_id: String,
            armed: bool,
        }
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let (server, task_id) = (self.server.clone(), self.task_id.clone());
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _ = server.cancel_task(&task_id).await;
                    });
                }
            }
        }
        let mut cancel = CancelOnDrop {
            server: self.clone(),
            task_id: created.task.task_id.clone(),
            armed: true,
        };
        let outcome = self
            .await_task(
                &created.task.task_id,
                created.task.poll_interval_ms,
                Some(Instant::now() + CALL_TIMEOUT),
                None,
            )
            .await;
        cancel.armed = false;
        outcome.into_output()
    }

    /// Hands a write that the server runs as a task to the conversation's
    /// task table, so the turn goes on. The call's resource guard moves
    /// with the task and stays held until the server-side work ends.
    async fn start_task(
        self: &Arc<Self>,
        tool: &str,
        created: CreateTaskResult,
        guard: Option<crate::tools::scheduling::Guard>,
    ) -> ToolOutput {
        let Some(runtime) = crate::runtime::current() else {
            // No conversation to report to: wait inline, as for any call.
            let _guard = guard;
            let outcome = self
                .await_task(
                    &created.task.task_id,
                    created.task.poll_interval_ms,
                    Some(Instant::now() + CALL_TIMEOUT),
                    None,
                )
                .await;
            return outcome.into_output();
        };
        let tasks = tasks_for(&runtime);
        let remote = created.task.task_id.clone();
        let task = tasks.adopt(
            self,
            tool,
            Work::Remote(Box::new(created)),
            &runtime,
            guard,
            crate::runtime::ticket(),
        );
        ToolOutput::ok(format!(
            "MCP task {} started: server `{}`, tool `{}` (server task `{}`). The server runs it in the \
             background; its result arrives in a later message. Use wait_tasks with task_id {} to wait for it.",
            task.id, self.name, tool, remote, task.id
        ))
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

/// How a managed MCP task stands, as the model and frontends see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    Completed,
    Failed,
    Stopped,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Running => "running",
            Phase::Completed => "completed",
            Phase::Failed => "failed",
            Phase::Stopped => "stopped",
        }
    }
}

/// The terminal state of a server task.
struct TaskOutcome {
    phase: Phase,
    output: Option<ToolOutput>,
    message: Option<String>,
}

impl TaskOutcome {
    fn new(phase: Phase, message: String) -> Self {
        Self {
            phase,
            output: None,
            message: Some(message),
        }
    }

    fn into_output(self) -> ToolOutput {
        match self.output {
            Some(output) => output,
            None => ToolOutput::error(
                self.message
                    .unwrap_or_else(|| "The MCP task ended without a result.".to_string()),
            ),
        }
    }
}

/// How long to wait between `tasks/get` polls: the server's suggestion,
/// within bounds that keep a fast task responsive and a slow one quiet.
fn poll_interval(suggested_ms: Option<u64>) -> Duration {
    const MIN: Duration = Duration::from_millis(200);
    const DEFAULT: Duration = Duration::from_millis(1000);
    const MAX: Duration = Duration::from_secs(10);
    match suggested_ms {
        Some(ms) => Duration::from_millis(ms).clamp(MIN, MAX),
        None => DEFAULT,
    }
}

/// Turns a completed `tools/call` result into tool output.
fn convert_result(result: CallToolResult) -> ToolOutput {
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

/// The same for a task result, which arrives as the `CallToolResult` JSON
/// object the server completed the task with.
fn convert_result_json(result: serde_json::Map<String, Value>) -> ToolOutput {
    let result = Value::Object(result);
    let content: Vec<Value> = result
        .get("content")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = convert_content(&content);
    let structured = result.get("structuredContent").filter(|v| !v.is_null());
    if content.is_empty()
        && let Some(structured) = structured
    {
        out.content = structured.to_string();
    }
    out.content = spill::shorten(&out.content, MAX_OUTPUT_BYTES, "mcp");
    out.is_error = result
        .get("isError")
        .and_then(|e| e.as_bool())
        .unwrap_or(false);
    if !out.is_error {
        out.value = structured.cloned().map(Box::new);
    }
    out
}

/// A `tools/call` request in flight. Abandoning the wait sends
/// `notifications/cancelled` to the server and drops the pending responder.
struct PendingCall {
    handle: Option<RequestHandle<RoleClient>>,
}

impl PendingCall {
    fn new(handle: RequestHandle<RoleClient>) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    /// Waits for the server's answer while the handle stays armed, so
    /// dropping this future cancels the request.
    async fn response(&mut self) -> Result<ServerResult, ServiceError> {
        let handle = self.handle.as_mut().expect("pending MCP call");
        (&mut handle.rx)
            .await
            .map_err(|_| ServiceError::TransportClosed)?
    }

    /// The answer arrived; there is nothing left to cancel.
    fn done(&mut self) {
        self.handle.take();
    }

    fn cancel(&mut self, reason: &str) {
        if let Some(handle) = self.handle.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let reason = reason.to_string();
            rt.spawn(async move {
                let _ = handle.cancel(Some(reason)).await;
            });
        }
    }
}

impl Drop for PendingCall {
    fn drop(&mut self) {
        self.cancel("the client abandoned the call");
    }
}

/// The `tools/call` answer as the response the client understands, matching
/// rmcp's own `call_tool_once`.
fn tool_response(result: ServerResult) -> Result<CallToolResponse, ServiceError> {
    match result {
        ServerResult::CallToolResult(result) => Ok(CallToolResponse::Complete(result)),
        ServerResult::InputRequiredResult(result) => Ok(CallToolResponse::InputRequired(result)),
        ServerResult::CreateTaskResult(result) => Ok(CallToolResponse::Task(result)),
        _ => Err(ServiceError::UnexpectedResponse),
    }
}

/// One conversation's long-running MCP tasks: writes a server runs as
/// background tasks (MCP Tasks extension, SEP-2663). A task outlives the
/// tool call that started it: it polls the server, reports its result
/// through the conversation's inbox, and can be waited for with `wait_tasks`
/// or stopped. Its resource guard stays held until the server-side work ends.
pub struct Tasks {
    inbox: Arc<Inbox>,
    executors: Arc<crate::runtime::executor::Executors>,
}

impl crate::runtime::executor::TaskExecutor for Task {
    fn id(&self) -> &str {
        &self.id
    }
    fn running(&self) -> bool {
        self.running()
    }
}

type WriteFuture = BoxFuture<'static, Result<CallToolResponse, String>>;

enum Work {
    Remote(Box<CreateTaskResult>),
    InFlight(WriteFuture),
}

struct PendingWrite {
    runtime: Arc<Runtime>,
    ticket: Option<crate::runtime::Ticket>,
    server: Arc<Server>,
    tool: String,
    guard: Option<crate::tools::scheduling::Guard>,
    future: Option<WriteFuture>,
}

impl PendingWrite {
    fn detach(&mut self) -> Arc<Task> {
        self.runtime.mcp_tasks().adopt(
            &self.server,
            &self.tool,
            Work::InFlight(self.future.take().unwrap()),
            &self.runtime,
            self.guard.take(),
            self.ticket.take(),
        )
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        if self.future.is_some() && tokio::runtime::Handle::try_current().is_ok() {
            self.detach();
        }
    }
}

/// One managed MCP task.
pub struct Task {
    ticket: Option<crate::runtime::Ticket>,
    pub id: String,
    pub server: String,
    pub tool: String,

    started: Instant,
    connection: Arc<Server>,
    runtime: Weak<Runtime>,
    inbox: Arc<Inbox>,
    state: Mutex<TaskState>,
    changed: Notify,
    check_now: Notify,
}

struct TaskState {
    phase: Phase,
    remote: Option<String>,
    cancel_requested: bool,
    uncertain: bool,
    /// The final output, once it ended.
    output: Option<ToolOutput>,
    /// Why it ended, or the server's latest status message while it runs.
    message: Option<String>,
    /// The resource ownership of the call that started it.
    guard: Option<crate::tools::scheduling::Guard>,
}

/// The MCP tasks of the current conversation.
pub fn current() -> Option<Arc<Tasks>> {
    crate::runtime::current().map(|runtime| runtime.mcp_tasks())
}

/// The task table of `runtime`, kept for as long as the conversation lives.
pub(crate) fn tasks_for(runtime: &Runtime) -> Arc<Tasks> {
    runtime.mcp_tasks()
}

impl Tasks {
    pub(crate) fn new(
        inbox: Arc<Inbox>,
        executors: Arc<crate::runtime::executor::Executors>,
    ) -> Self {
        Self { inbox, executors }
    }

    /// Starts managing `created`, a write `server` runs as a task on `tool`.
    /// `guard` is the call's resource ownership: it stays held, labelled with
    /// the task id, until the server-side work ends.
    fn adopt(
        &self,
        server: &Arc<Server>,
        tool: &str,
        work: Work,
        runtime: &Arc<Runtime>,
        guard: Option<crate::tools::scheduling::Guard>,
        ticket: Option<crate::runtime::Ticket>,
    ) -> Arc<Task> {
        let task = Arc::new(Task {
            id: self.executors.mcp.next_id("mcp"),
            ticket,
            server: server.name.clone(),
            tool: tool.to_string(),
            started: Instant::now(),
            connection: server.clone(),
            runtime: Arc::downgrade(runtime),
            inbox: self.inbox.clone(),
            state: Mutex::new(TaskState {
                phase: Phase::Running,
                output: None,
                remote: None,
                cancel_requested: false,
                uncertain: false,
                message: None,
                guard,
            }),
            changed: Notify::new(),
            check_now: Notify::new(),
        });
        if let Some(guard) = &mut task.state.lock().unwrap().guard {
            guard.held_in_background(task.id.clone());
        }
        self.executors.mcp.register(task.clone());
        if let Some(ticket) = &task.ticket {
            let weak = Arc::downgrade(&task);
            ticket.handoff(&task.id, crate::runtime::TaskKind::Mcp, move || {
                if let Some(task) = weak.upgrade() {
                    task.request_cancel();
                }
            });
        }
        let watched = task.clone();
        tokio::spawn(async move {
            watched.watch(work).await;
        });
        runtime.changed();
        task
    }

    pub fn get(&self, id: &str) -> Result<Arc<Task>, String> {
        self.executors.mcp.get(id, "MCP task")
    }

    pub fn running(&self) -> Vec<Arc<Task>> {
        self.executors.mcp.running()
    }

    pub fn pending(&self) -> usize {
        self.running().len()
    }

    /// Drops the completion report of `id` from the inbox once its result
    /// was taken out another way.
    pub fn acknowledge(&self, id: &str) {
        self.inbox.acknowledge(id);
    }

    /// Return immediately. The intent wakes the conversation, while the
    /// actual outcome arrives only after the server confirms a terminal state.
    pub async fn stop_for_user(&self, id: &str, wake: bool) -> Result<bool, String> {
        let task = self.get(id)?;
        if !task.request_cancel() {
            return Ok(false);
        }
        self.inbox.push(format!(
            "<mcp-task-notification>\nThe user requested cancellation of MCP task {}. Remote completion is unconfirmed. Do not repeat this write.\n</mcp-task-notification>", task.id
        ), wake);
        Ok(true)
    }

    pub async fn stop(&self, id: &str) -> Result<bool, String> {
        Ok(self.get(id)?.request_cancel())
    }

    pub fn stop_all(&self) -> usize {
        self.running()
            .iter()
            .filter(|task| task.request_cancel())
            .count()
    }

    /// The tasks that still run, for runtime snapshots.
    pub fn snapshot(&self) -> Vec<Value> {
        self.running()
            .iter()
            .map(|task| {
                let state = task.state.lock().unwrap();
                let mut item = json!({
                    "id": task.id, "runtime_task": task.ticket.as_ref().map(|t| t.id()),
                    "server": task.server,
                    "tool": task.tool,
                    "status": state.status(),
                    "cancel_requested": state.cancel_requested,
                    "elapsed_ms": task.started.elapsed().as_millis() as u64,
                });
                if let Some(message) = &state.message {
                    item["message"] = json!(message);
                }
                item
            })
            .collect()
    }
}

impl Drop for Tasks {
    fn drop(&mut self) {
        self.stop_all();
    }
}

impl TaskState {
    fn status(&self) -> &'static str {
        match self.phase {
            Phase::Running if self.uncertain => "unknown",
            Phase::Running if self.cancel_requested => "cancelling",
            phase => phase.as_str(),
        }
    }
}

impl Task {
    fn request_cancel(self: &Arc<Self>) -> bool {
        let remote = {
            let mut state = self.state.lock().unwrap();
            if state.phase != Phase::Running || state.cancel_requested {
                return false;
            }
            state.cancel_requested = true;
            state.message =
                Some("Cancellation requested. Waiting for the remote write to finish.".into());
            state.remote.clone()
        };
        if let Some(ticket) = &self.ticket {
            ticket.cancelling();
        }
        if let Some(remote) = remote {
            self.cancel_remote(remote);
        }
        self.notify_runtime();
        true
    }

    fn cancel_remote(self: &Arc<Self>, remote: String) {
        let task = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(e) = task.connection.cancel_task(&remote).await {
                    task.uncertain(format!(
                        "Cancellation unconfirmed ({e}). Checking the server."
                    ));
                }
                task.check_now.notify_one();
            });
        }
    }

    fn uncertain(&self, message: String) {
        let mut state = self.state.lock().unwrap();
        if state.phase != Phase::Running
            || (state.uncertain && state.message.as_ref() == Some(&message))
        {
            return;
        }
        state.uncertain = true;
        state.message = Some(message);
        drop(state);
        self.notify_runtime();
    }

    fn observed(&self, message: Option<String>) {
        let mut state = self.state.lock().unwrap();
        if !state.uncertain && state.message == message {
            return;
        }
        state.uncertain = false;
        state.message = message;
        drop(state);
        self.notify_runtime();
    }

    pub fn running(&self) -> bool {
        self.state.lock().unwrap().phase == Phase::Running
    }

    pub async fn finished(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self.running() {
                return;
            }
            changed.await;
        }
    }

    /// How it stands; with the output once it ended.
    pub fn result(&self) -> Value {
        let state = self.state.lock().unwrap();
        let mut result = json!({
            "task_id": self.id,
            "status": state.status(),
            "server": self.server,
            "tool": self.tool,
            "elapsed_ms": self.started.elapsed().as_millis() as u64,
        });
        if let Some(message) = &state.message {
            result["message"] = json!(message);
        }
        if let Some(output) = &state.output {
            result["output"] = json!(output.content);
            result["is_error"] = json!(output.is_error);
        }
        result
    }

    /// Polls the server until the task ends, then records and reports it.
    async fn run(self: &Arc<Self>, work: Work) -> TaskOutcome {
        let created = match work {
            Work::Remote(created) => *created,
            Work::InFlight(future) => match future.await {
                Ok(CallToolResponse::Task(created)) => created,
                Ok(CallToolResponse::Complete(result)) => {
                    let output = convert_result(result);
                    return TaskOutcome {
                        phase: if output.is_error {
                            Phase::Failed
                        } else {
                            Phase::Completed
                        },
                        output: Some(output),
                        message: None,
                    };
                }
                Ok(_) => {
                    return TaskOutcome::new(
                        Phase::Failed,
                        "MCP write needs client input or returned an unexpected response.".into(),
                    );
                }
                Err(e) => {
                    return TaskOutcome::new(
                        Phase::Failed,
                        format!(
                            "MCP write failed ({e}). Its effects are unknown. Do not replay it."
                        ),
                    );
                }
            },
        };
        let remote = created.task.task_id;
        let cancel = {
            let mut state = self.state.lock().unwrap();
            state.remote = Some(remote.clone());
            state.message = created.task.status_message;
            state.cancel_requested
        };
        if cancel {
            self.cancel_remote(remote.clone());
        }
        self.connection
            .await_task(&remote, created.task.poll_interval_ms, None, Some(self))
            .await
    }

    async fn watch(self: &Arc<Self>, work: Work) {
        let outcome = self.run(work).await;
        let guard = {
            let mut state = self.state.lock().unwrap();
            if state.phase != Phase::Running {
                return;
            }
            state.phase = outcome.phase;
            state.output = outcome.output;
            state.message = outcome.message;
            let guard = state.guard.take();
            // The report goes out under the state lock, so nobody sees it
            // finished but unreported.
            if self.runtime.strong_count() > 0
                && let Some(report) = self.notification(&state)
            {
                self.inbox.push_completion(self.id.clone(), report);
            }
            guard
        };
        drop(guard);
        if let Some(ticket) = &self.ticket {
            use crate::runtime::TaskState as End;
            ticket.finish(
                match outcome.phase {
                    Phase::Completed => End::Completed,
                    Phase::Stopped => End::Cancelled,
                    _ => End::Failed,
                },
                None,
            );
        }
        self.notify_runtime();
        self.changed.notify_waiters();
    }

    fn notify_runtime(&self) {
        if let Some(runtime) = self.runtime.upgrade() {
            runtime.changed();
        }
    }

    fn notification(&self, state: &TaskState) -> Option<String> {
        let detail = match (&state.output, &state.message) {
            (Some(output), _) if !output.content.trim().is_empty() => {
                spill::shorten(output.content.trim(), MAX_EVENT_REPORT_BYTES, "mcp-task")
            }
            (_, Some(message)) => message.clone(),
            _ => "(no output)".to_string(),
        };
        Some(format!(
            "<mcp-task-notification>\nMCP task {} (server `{}`, tool `{}`) {}.\n{detail}\n</mcp-task-notification>",
            self.id,
            self.server,
            self.tool,
            state.phase.as_str()
        ))
    }
}

/// Starts or reaches the server and initializes the session. A stdio
/// server's log starts afresh unless `append` (when reconnecting, so the
/// reason it went away stays).
async fn open(name: &str, config: &ServerConfig, append: bool) -> Result<Service> {
    // SEP-2663: a server may run a long tool call as a task, which this
    // client polls with `tasks/get` and can ask to cancel with `tasks/cancel`.
    let mut capabilities = ClientCapabilities::default();
    let mut extensions = ExtensionCapabilities::new();
    extensions.insert(TASKS_EXTENSION_ID.to_string(), serde_json::Map::new());
    capabilities.extensions = Some(extensions);
    let info = ClientConfig::new(
        capabilities,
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
    /// A read-only call is cancelled on steer: an in-flight `tools/call`
    /// sends `notifications/cancelled`, and a server task it already
    /// returned is asked to cancel with `tasks/cancel` ([Server::call_once],
    /// [Server::await_read_task]). A write that has already begun must be
    /// accounted for: it finishes (and a server task it returns is handed to
    /// the task table before the steer is processed). Only a server's
    /// `readOnlyHint: true` makes a tool read-only; a missing or untrusted
    /// hint counts as a write.
    fn on_steer(&self) -> crate::runtime::OnSteer {
        if self.read_only {
            crate::runtime::OnSteer::Cancel
        } else {
            crate::runtime::OnSteer::Finish
        }
    }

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
            Value::Object(args) => {
                self.server
                    .call(&self.tool, args, self.read_only, None)
                    .await
            }
            _ => ToolOutput::error("Invalid input: expected a JSON object"),
        }
    }

    /// The dispatcher's admission guard moves with the call, so a write the
    /// server runs as a background task keeps its resource ownership until
    /// the server-side work ends.
    async fn run_admitted(
        &self,
        input: Value,
        guard: crate::tools::scheduling::Guard,
    ) -> ToolOutput {
        match input {
            Value::Object(args) => {
                self.server
                    .call(&self.tool, args, self.read_only, Some(guard))
                    .await
            }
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
