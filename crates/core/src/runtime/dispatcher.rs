use super::{Identity, Phase, phase};
use crate::tools::{
    Tool, ToolOutput,
    scheduling::{self, Access, Guard},
};
use serde_json::Value;

/// What the dispatcher may do *after* the tool has begun. Unknown tools
/// must finish: dropping a future cannot roll back an external write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnSteer {
    #[default]
    Finish,
    Cancel,
    /// The handler owns a process, child agent or script boundary.
    Cooperate,
}

const NOT_STARTED: &str = "Not run: a new instruction arrived before execution. Read it before deciding whether this call is still needed.";

/// Pre-execution work is always interruptible, even for a mutation which
/// must run to completion once admitted. Dropping the wait revokes its ticket.
pub(crate) async fn admission<T>(
    stage: Phase,
    future: impl Future<Output = T>,
) -> Result<T, String> {
    phase(stage);
    tokio::select! {
        biased;
        _ = super::cancelled() => { super::skipped(); Err("Not run: the user cancelled this task before execution.".to_owned()) },
        _ = super::steering() => { super::skipped(); Err(NOT_STARTED.to_owned()) },
        result = future => Ok(result),
    }
}

/// A hook or observation after the call has already run (PostToolUse,
/// PostToolBatch, PermissionDenied): a new instruction stops waiting for it
/// immediately, while the result already produced is kept. `None` means the
/// hook was skipped and the caller should say so.
///
/// Like [`admission`], this watches [`super::steering`] directly rather than
/// going through `yield_requested`'s 350ms grace window: a hook is a safe tool
/// boundary, so a steer should yield at once instead of waiting out the grace
/// meant for a running process or cooperatively-stopping tool. A steer
/// withdrawn within that window may have skipped a hook that had not started
/// yet (or had already finished); that is deliberate, the operation's result
/// is kept and the skip is reported.
pub(crate) async fn steerable<T>(stage: Phase, future: impl Future<Output = T>) -> Option<T> {
    phase(stage);
    // Let a hook that has already finished (or finishes without waiting) keep
    // its result; stop waiting as soon as a new instruction is waiting.
    tokio::pin!(future);
    tokio::select! {
        biased;
        result = &mut future => Some(result),
        _ = super::steering() => None,
        _ = super::cancelled() => None,
    }
}

pub(crate) async fn acquire(access: Access) -> Result<Guard, String> {
    let wait = scheduling::acquire_observed(access, super::requester(), |blocker| {
        let holder = (blocker.session.is_some()
            || blocker.task.is_some()
            || blocker.agent.is_some())
        .then(|| Identity {
            session: blocker.session.clone(),
            task: blocker.task,
            agent: blocker.agent.clone(),
            agent_type: blocker.agent_type.clone(),
        });
        phase(Phase::Resource {
            resource: blocker.resource.clone(),
            owner_task: blocker.runtime_task.clone(),
            owner: blocker.owner.clone(),
            background: blocker.background.clone(),
            queued: blocker.queued,
            holder,
        });
    });
    let guard = admission(Phase::Preparing, wait).await?.inspect_err(|_| {
        if let Some(ticket) = super::ticket() {
            ticket.conflict_refused();
        }
    })?;
    // Keep the lease while the journal commits. Cancellation during this
    // barrier can still revoke admission without starting an executor.
    if let Some(runtime) = super::current() {
        admission(Phase::Running, runtime.manager().flush())
            .await?
            .map_err(|e| format!("Could not journal tool execution: {e:#}"))?;
    }
    Ok(guard)
}

pub(crate) async fn dispatch(tool: &dyn Tool, input: Value) -> ToolOutput {
    use sha2::{Digest, Sha256};
    let access = tool.access(&input);
    let policy = tool.on_steer();
    if let Some(ticket) = super::ticket() {
        let label = match &access {
            Access::Concurrent => "concurrent",
            Access::Workspace => "workspace",
            Access::WorkspaceRead => "workspace_read",
            Access::Startup => "startup",
            Access::Resource(_) => "resource",
            Access::File(_) => "file",
        };
        let mut digest = Sha256::new();
        let _ = serde_json::to_writer(&mut digest, &input);
        ticket.describe(policy, label, format!("{:x}", digest.finalize()));
    }
    let guard = match acquire(access).await {
        Ok(guard) => guard,
        Err(error) => return ToolOutput::error(error),
    };
    let run = tool.run_admitted(input, guard);

    tokio::pin!(run);
    tokio::select! {
        biased;
        result = &mut run => result,
        _ = super::cancelled(), if policy != OnSteer::Finish && !tool.drains_on_cancel() => {
            super::skipped();
            ToolOutput::error("This task was cancelled by the user. Check any partial effects before retrying.")
        }
        _ = super::yield_requested(), if policy != OnSteer::Cooperate => match policy {
            OnSteer::Cancel => { super::skipped(); ToolOutput::error(
                "Stopped waiting for this read-only operation to process a new instruction. No result was collected."
            ) },
            _ => {
                phase(Phase::Finishing);
                run.await
            }
        }
    }
}
