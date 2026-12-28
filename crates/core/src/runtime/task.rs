//! Runtime protocol v1. Only identifiers, categories and measurements cross
//! this boundary. Commands, arguments, paths, model text and raw errors belong
//! to their existing permission-controlled transcript / output stores.

use super::{OnSteer, Phase};
use serde::{Deserialize, Serialize};

pub const VERSION: u8 = 1;
pub type TaskId = String;
pub type CancelPolicy = OnSteer;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Process,
    BackgroundProcess,
    Service,
    Subagent,
    Script,
    Mcp,
    Web,
    Browser,
    Wait,
    Approval,
    Office,
    File,
    Hook,
    #[serde(other)]
    External,
}

impl TaskKind {
    pub(super) fn for_tool(tool: &str) -> Self {
        match tool {
            "bash" | "ssh" => Self::Process,
            "agent" | "message_agent" | "wait_tasks" => Self::Wait,
            "code" => Self::Script,
            "web_fetch" | "deepseek_search" | "deepseek_fetch" => Self::Web,
            "ask_user_question" => Self::Approval,
            "read" | "write" | "edit" | "grep" | "glob" => Self::File,
            "PostToolBatch" => Self::Hook,
            _ if tool.starts_with("mcp__") => Self::Mcp,
            _ if tool.starts_with("chrome_") || tool.starts_with("browser_") => Self::Browser,
            _ if tool.starts_with("office") => Self::Office,
            _ => Self::External,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Waiting,
    Background,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl TaskState {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }

    pub(super) fn event(self) -> &'static str {
        match self {
            Self::Completed => "task.completed",
            Self::Failed => "task.failed",
            Self::Cancelled => "task.cancelled",
            Self::Interrupted => "task.interrupted",
            Self::Waiting => "task.waiting",
            _ => "task.phase",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum WaitReason {
    Hook,
    Permission,
    Approval,
    UserQuestion,
    Resource {
        owner_task: Option<TaskId>,
        background: Option<String>,
        queued: bool,
    },
    Capacity,
    Parent {
        tasks: Vec<String>,
    },
}

impl WaitReason {
    pub(super) fn from_phase(phase: &Phase) -> Option<Self> {
        Some(match phase {
            Phase::Preparing | Phase::PostHook => Self::Hook,
            Phase::Permission => Self::Permission,
            Phase::Approval => Self::Approval,
            Phase::Question => Self::UserQuestion,
            Phase::Capacity => Self::Capacity,
            Phase::Resource {
                owner_task,
                background,
                queued,
                ..
            } => Self::Resource {
                owner_task: owner_task.clone(),
                background: background.clone(),
                queued: *queued,
            },
            Phase::Waiting { tasks } => Self::Parent {
                tasks: tasks.clone(),
            },
            Phase::Running | Phase::Finishing => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskDescriptor {
    pub id: TaskId,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub call_id: Option<String>,
    pub parent: Option<TaskId>,
    pub kind: TaskKind,
    pub tool: String,
    pub cancel: CancelPolicy,
    pub created_at: u64,
    pub access: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_digest: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Timings {
    pub tool_queue_ms: u64,
    pub tool_exec_ms: u64,
    pub hook_ms: u64,
    pub permission_ms: u64,
    pub resource_wait_ms: u64,
    pub capacity_wait_ms: u64,
    pub dependency_wait_ms: u64,
    pub handoff_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Durability {
    #[default]
    Ephemeral,
    Recoverable,
    Adoptable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskView {
    #[serde(flatten)]
    pub descriptor: TaskDescriptor,
    pub state: TaskState,
    #[serde(default)]
    pub durability: Durability,
    pub phase: String,
    pub wait: Option<WaitReason>,
    pub background: bool,
    pub handle: Option<String>,
    pub elapsed_ms: u64,
    pub updated_at: u64,
    pub seq: u64,
    pub timing: Timings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
}

impl TaskView {
    pub fn id(&self) -> &str {
        &self.descriptor.id
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskEvent {
    pub v: u8,
    pub seq: u64,
    pub at: u64,
    pub session_id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<QueueChange>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueChange {
    pub agent_id: Option<String>,
    pub pending: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub v: u8,
    pub seq: u64,
    pub session_id: String,
    pub tasks: Vec<TaskView>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitMode {
    Any,
    #[default]
    All,
}

#[derive(Debug, Serialize)]
pub struct WaitOutcome {
    pub v: u8,
    pub seq: u64,
    pub reason: &'static str,
    pub tasks: Vec<TaskView>,
}
