//! Wait for task results without spending model requests on status polling.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::{join_all, select_all};
use serde::Deserialize;
use serde_json::{Value, json};

use super::shells::{Shell, Shells};
use super::{Tool, ToolOutput, parse_input};
use crate::extensions::mcp;
use crate::subagent::runtime::Run;

/// Models tend to look in every second otherwise; the wait ends by itself
/// as soon as there is something to go on with.
const MIN_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

pub struct WaitTasksTool;

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Any,
    #[default]
    All,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(default)]
    task_ids: Vec<String>,
    #[serde(default)]
    mode: Mode,
    timeout_ms: Option<u64>,
}

enum Handle {
    Shell(Arc<Shell>),
    Agent(Run),
    Mcp(Arc<mcp::Task>),
}

impl Handle {
    fn id(&self) -> String {
        match self {
            Self::Shell(shell) => shell.id.clone(),
            Self::Agent(run) => run.child.id.clone(),
            Self::Mcp(task) => task.id.clone(),
        }
    }

    fn running(&self) -> bool {
        match self {
            Self::Shell(shell) => shell.running(),
            Self::Agent(run) => run.running(),
            Self::Mcp(task) => task.running(),
        }
    }

    async fn finished(&self) {
        match self {
            Self::Shell(shell) => shell.finished().await,
            Self::Agent(run) => run.finished().await,
            Self::Mcp(task) => task.finished().await,
        }
    }

    /// How it stands. A command's output comes with it. A subagent's report
    /// is in the inbox already, which the next request takes along. An MCP
    /// task's result is here and in the inbox; taking it acknowledges the
    /// inbox report.
    fn result(&self, shells: &Shells) -> Value {
        match self {
            Self::Shell(shell) => {
                // Status, output and the completion acknowledgement come
                // from one lock, so a report is consumed exactly once.
                let result = shell.result_with_output();
                if result["status"] != "running" {
                    shells.acknowledge(result["task_id"].as_str().unwrap());
                }
                result
            }
            Self::Agent(run) => run.standing(),
            Self::Mcp(task) => {
                let result = task.result();
                if matches!(
                    result["status"].as_str(),
                    Some("stopped" | "failed" | "completed")
                ) && let Some(tasks) = mcp::current()
                {
                    tasks.acknowledge(&task.id);
                }
                result
            }
        }
    }
}

#[async_trait]
impl Tool for WaitTasksTool {
    fn name(&self) -> &str {
        "wait_tasks"
    }

    fn description(&self) -> &str {
        "Wait for background commands, subagents and long-running MCP tasks when you cannot go on without \
         their results. It returns as soon as they finish, with the output of commands and the result of MCP \
         tasks; reports of subagents follow it. A message from the user or the timeout ends the wait, not the \
         tasks. While there is other work do that instead: results arrive by themselves. Do not wait for \
         services such as dev servers, which do not end; check that they are ready."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "task_ids": {"type": "array", "items": {"type": "string"}, "maxItems": 16,
                "description": "Shell ids from bash, agent_ids from agent, or MCP task ids (mcp_N) from an MCP tool. Default: all that run."},
            "mode": {"type": "string", "enum": ["any", "all"], "description": "Whether to wait for all of them (default) or until any one finishes."},
            "timeout_ms": {"type": "integer", "description": "Default 300000, at least 10000 and at most 600000."}
        }, "additionalProperties": false})
    }

    fn read_only(&self) -> bool {
        true
    }

    fn on_steer(&self) -> crate::runtime::OnSteer {
        crate::runtime::OnSteer::Cooperate
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: Input = parse_input!(input);
        let mut ids = std::collections::HashSet::new();
        if input.task_ids.len() > 16 || !input.task_ids.iter().all(|id| ids.insert(id)) {
            return ToolOutput::error("task_ids takes up to 16 different ids");
        }
        let timeout = input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        let timeout = timeout.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
        let Some(shells) = super::shells::current() else {
            return ToolOutput::error("wait_tasks only runs within a conversation");
        };
        let subagents = crate::subagent::runtime::current().map(|(agents, _)| agents);
        let mut handles = Vec::new();
        for id in &input.task_ids {
            if id.starts_with("shell_") {
                match shells.get(id) {
                    Ok(shell) => handles.push(Handle::Shell(shell)),
                    Err(e) => return ToolOutput::error(e),
                }
            } else if id.starts_with("mcp_") {
                let Some(tasks) = mcp::current() else {
                    return ToolOutput::error("MCP tasks only exist within a conversation");
                };
                match tasks.get(id) {
                    Ok(task) => handles.push(Handle::Mcp(task)),
                    Err(e) => return ToolOutput::error(e),
                }
            } else if let Some(subagents) = &subagents {
                match subagents.latest(id) {
                    Ok(run) => handles.push(Handle::Agent(run)),
                    Err(e) => return ToolOutput::error(e.to_string()),
                }
            } else {
                return ToolOutput::error(format!("No subagent {id} in this conversation"));
            }
        }
        if handles.is_empty() {
            handles.extend(shells.pending_tasks().into_iter().map(Handle::Shell));
            let runs = subagents.iter().flat_map(|subagents| subagents.running());
            handles.extend(runs.map(Handle::Agent));
            if let Some(tasks) = mcp::current() {
                handles.extend(tasks.running().into_iter().map(Handle::Mcp));
            }
        }
        if handles.is_empty() {
            return ToolOutput::ok("Nothing is running in the background.");
        }
        let waiting = handles.iter().any(Handle::running);
        let _waiting =
            waiting.then(|| crate::runtime::waiting(handles.iter().map(Handle::id).collect()));
        let wait = async {
            match input.mode {
                Mode::All => {
                    join_all(handles.iter().map(Handle::finished)).await;
                }
                Mode::Any => {
                    select_all(handles.iter().map(|h| Box::pin(h.finished()))).await;
                }
            }
        };
        let reason = tokio::select! {
            biased;
            _ = wait => "completed",
            _ = shells.input_wanted() => "input",
            _ = tokio::time::sleep(Duration::from_millis(timeout)) => "timeout",
        };
        let tasks: Vec<Value> = handles.iter().map(|h| h.result(&shells)).collect();
        ToolOutput::ok(json!({"reason": reason, "tasks": tasks}).to_string())
    }
}
