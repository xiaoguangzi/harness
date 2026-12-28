//! Waits pin a particular executor run while names may be reused. They never
//! hold the journal lock across an await or cancel a target on timeout.
use super::{TaskManager, WaitMode};
use crate::agent::Inbox;
use crate::extensions::mcp;
use crate::subagent::runtime::Run;
use crate::tools::shells::{Kind, Shell, Shells};
use futures::future::{join_all, select_all};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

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

impl TaskManager {
    pub(crate) async fn join(
        &self,
        shells: &Shells,
        task_ids: &[String],
        mode: WaitMode,
        timeout: Duration,
    ) -> Result<Option<Value>, String> {
        let subagents = crate::subagent::runtime::current().map(|(agents, _)| agents);
        let mut handles = Vec::new();
        for id in task_ids {
            if id.starts_with("shell_") {
                match shells.get(id) {
                    Ok(shell) => handles.push(Handle::Shell(shell)),
                    Err(e) => return Err(e),
                }
            } else if id.starts_with("mcp_") {
                let Some(tasks) = mcp::current() else {
                    return Err("MCP tasks only exist within a conversation".into());
                };
                match tasks.get(id) {
                    Ok(task) => handles.push(Handle::Mcp(task)),
                    Err(e) => return Err(e),
                }
            } else if let Some(subagents) = &subagents {
                match subagents.latest(id) {
                    Ok(run) => handles.push(Handle::Agent(run)),
                    Err(e) => return Err(e.to_string()),
                }
            } else {
                return Err(format!("No subagent {id} in this conversation"));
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
            return Ok(None);
        }
        let _waiting = handles
            .iter()
            .any(Handle::running)
            .then(|| super::waiting(handles.iter().map(Handle::id).collect()));
        let reason = tokio::select! {
            biased;
            _ = wait_handles(&handles, mode) => "completed",
            _ = shells.input_wanted() => "input",
            _ = tokio::time::sleep(timeout) => "timeout",
        };
        let tasks: Vec<_> = handles.iter().map(|h| h.result(shells)).collect();
        Ok(Some(json!({"reason": reason, "tasks": tasks})))
    }

    /// Children aggregate all task reports into one model request. A new
    /// steer can return control before those tasks finish. Services outlive
    /// this join. No new tools can be started by this child until it returns.
    pub(crate) async fn wait_for_background(&self, inbox: &Inbox) {
        let mut handles: Vec<_> = self
            .executors
            .processes
            .running()
            .into_iter()
            .filter(|s| s.kind == Kind::Task)
            .map(Handle::Shell)
            .collect();
        handles.extend(self.executors.mcp.running().into_iter().map(Handle::Mcp));
        tokio::select! {
            _ = wait_handles(&handles, WaitMode::All) => {}
            _ = inbox.input_wanted() => {}
        }
    }
}

async fn wait_handles(handles: &[Handle], mode: WaitMode) {
    match mode {
        WaitMode::All => {
            join_all(handles.iter().map(Handle::finished)).await;
        }
        WaitMode::Any => {
            select_all(handles.iter().map(|h| Box::pin(h.finished()))).await;
        }
    }
}
