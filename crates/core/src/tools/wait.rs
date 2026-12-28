//! Wait for task results without spending model requests on status polling.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, ToolOutput, parse_input};
use crate::runtime::WaitMode;

/// Models tend to look in every second otherwise; the wait ends by itself
/// as soon as there is something to go on with.
const MIN_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

pub struct WaitTasksTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(default)]
    task_ids: Vec<String>,
    #[serde(default)]
    mode: WaitMode,
    timeout_ms: Option<u64>,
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
        let Some(runtime) = crate::runtime::current() else {
            return ToolOutput::error("wait_tasks only runs within a conversation");
        };
        match runtime
            .manager()
            .join(
                &runtime.shells,
                &input.task_ids,
                input.mode,
                Duration::from_millis(timeout),
            )
            .await
        {
            Ok(Some(result)) => ToolOutput::ok(result.to_string()),
            Ok(None) => ToolOutput::ok("Nothing is running in the background."),
            Err(error) => ToolOutput::error(error),
        }
    }
}
