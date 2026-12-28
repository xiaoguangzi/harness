# P2 长期架构：统一任务管理器、稳定运行时协议与可恢复执行

> 本文保留 P2 设计时的差距和建议。最新实现与验证结果以 [architecture-runtime.md](architecture-runtime.md) 为准。

## 1. 范围与目标

当前重构已经完成「对话推进 / 任务执行 / 资源所有权」的分离，但长期执行的外部工具仍分散在各自的表、信号量和循环里：后台命令表、子 Agent 运行时、Code Mode 脚本、`wait_tasks`、MCP、Web/Chrome、审批等待各自维护部分状态，且只存在于进程内。P2 的目标是把这些能力收敛到一个可观测、可取消、可恢复的统一执行平面。

### 1.1 目标

1. **统一任务管理器**：将所有长期执行的外部工具（Bash/SSH 前台与后台进程、后台服务、子 Agent、Code Mode 脚本、MCP 调用、Web/Chrome 操作、`wait_tasks`、Office 长任务、审批/提问等待）纳入统一任务模型与生命周期管理。
2. **稳定 Runtime 协议**：任务状态、取消、等待、进度与完成事件使用版本化、可重放的协议，供 Agent Loop、子 Agent、CLI、桌面 UI、HTTP API 与 SDK 共用；不再依赖各工具的临时事件或轮询。
3. **高冲突写入自动工作树**：多个 Agent/会话并发写入同一工作区时，按冲突信号自动分配独立 git worktree，并保留清晰的合并/清理流程。
4. **可恢复任务状态**：任务状态、事件、后台进程、工作树租约与审批等待持久化，应用/服务重启后可判断中断、恢复可恢复任务并修复对话历史。
5. **运行时指标**：统一采集工具排队时间、实际执行时间、消息响应时间、资源竞争与恢复情况，用于定位阻塞和评估调度效果。
6. **消除剩余工具内部调度**：逐步移除各工具内部的信号量、超时循环、直接调度器调用和重复状态机，只保留工具语义与执行器适配。

### 1.2 非目标与约束

- 不改变模型协议、会话历史格式和现有工具输入 schema；现有 CLI/桌面行为默认保持兼容。
- 不承诺外部副作用的「恰好一次」执行；重启恢复以「不重复执行有副作用的已开始调用」为原则。
- 不把资源调度器变成分布式锁或跨机器协调器；仍限于本机 Harness 进程与共享工作区。
- 不要求所有工具立即迁移；采用适配器与特性开关分阶段迁移，旧字段保留到消费者迁移完成。
- 工作树隔离仍要求 git 仓库，且不能替代 OS 沙箱；不改变 worktree 共享 `.git` 的既有事实。

## 2. 现状盘点与差距

| 领域 | 当前实现 | 差距 / P2 方向 |
| --- | --- | --- |
| 任务登记 | `crates/core/src/runtime/mod.rs` 中每会话 `BTreeMap<u64, Task>`，阶段 `Phase`（含 `PostHook`），`Identity`（session/task/agent/agent_type），`wait_priority` 选择等待原因，随调用 drop 删除 | **已落地**：身份、阶段与等待原因、`runtime`/`status` SSE 推送、`/api/runtime/resources` 的 `{entries, tasks}`、父任务快照 `agents` 与 `tasks`；**差距**：仍仅内存、无稳定全局任务 ID、无持久化、无任务级事件流与序号重放，需统一任务表与状态机 |
| 取消/让出 | `dispatcher.rs` 的 `OnSteer`（Cancel/Cooperate/Finish）、执行前 `admission`、`steerable` + `Phase::PostHook`（PostToolUse/PostToolUseFailure/PermissionDenied/PostToolBatch 可被 Steer 跳过且保留已执行结果；Hook 边界不设 350ms 宽限期，Steer 到达即跳过，撤回不恢复） | 策略已统一、后置钩子可跳过；但取消结果没有稳定事件；硬停止与协作取消的协议边界未形式化 |
| 进程 | `runtime/process.rs` 统一 Bash/SSH 生命周期；`tools/shells.rs` 每会话 `Semaphore(8)`、命令表、1 MiB 内存窗口 + 64 MB 私有日志与 16 条已结束历史；自然退出与用户停止（`stop`/`stop_all`/`stop_for_user(wake)`）触发 Runtime 变更与通知 | 进程表与配额在工具内；重启无法接管或判定中断；需迁入 TaskManager/ProcessExecutor 与持久 TaskStore |
| 子 Agent | `subagent/runtime.rs` 独立的 `MAX_RUNNING = 8`、`check_capacity`、保存记录；`Subagents::send/wait` 投递与等待分离，`message_agent` 支持 `delivery`/`run_in_background`；`wait_for_background` 合并后台命令与 MCP 任务报告（Steer 可打断）；子 Runtime `Identity.task` 填父任务 ID、`on_change` 转发到父任务与父快照 `agents` | 仍与后台命令配额分离；任务状态、等待原因和完成事件未进入统一协议，保存仍为 30 秒快照而非 TaskStore |
| Code Mode | `tools/code/mod.rs` 自己的并发循环、超时、Steer 停止与 `StopOnDrop`；嵌套调用按脚本提交顺序登记共享 `FileOrder`（`FileClaim`）；Steer 后 500ms 有界等待并 drain 已开始调用 | 脚本与嵌套工具调用尚未作为统一父子任务登记到 TaskManager；脚本停止与结果协议未统一；与顶层 `edit`/`write` 的跨边界顺序受 `code` 动态文件声明限制 |
| Wait | `tools/wait.rs` 自己的超时/Steer 循环与 `runtime::waiting`；支持 `shell_N`、子 Agent 与 `mcp_N`，取走结果时确认 Inbox 报告 | 应成为 TaskManager 的 wait 原语适配器；超时/取消事件需稳定 |
| 外部工具 | MCP `readOnlyHint` 缺失按写处理；可取消请求放弃时发 `notifications/cancelled`，只读服务器任务 `CancelOnDrop` 发 `tasks/cancel`；写服务器任务由会话级 `Tasks` 表托管为 `mcp_N`（`Tasks::stop/stop_all/snapshot`；`stop_in_background` 本地立即停止并通知、后台发 `tasks/cancel`，`stop_all` 只统计实际停止的任务；`wait_tasks` 支持、Runtime 快照 `tasks`、`/api/runtime/resources`、`stop_process` 兼容 `mcp_N`、桌面运行任务菜单）；Web/Chrome 通过 `Access` 准入；Office 按动作选择 `Access` | `Tasks` 仍是会话内局部表，未进入统一 TaskManager 与持久化；无统一任务级事件、恢复语义；MCP 写操作中断后只能标为中断 |
| 文件工具 | `FileTracker`、`Batch` 与 `FileOrder`/`FileClaim`（顶层调用、Code Mode 嵌套按脚本提交顺序、`office_author` 的 `output_path` 均登记同文件声明）、`Access::File` | **已落地**：批内与脚本内同文件顺序、跨会话 File 串行；**差距**：`code` 动态写与同批顶层 `edit`/`write` 的跨边界顺序无法还原，缺少跨会话/子 Agent 的高冲突检测与自动隔离 |
| 调度器 | `crates/workspace/src/scheduling.rs` 公平队列、原子多资源、1 秒后台冲突反馈、取消即撤销；`bash::run_for_user` 已接入 `runtime::call`/`runtime::acquire`（含后台冲突快速反馈；CLI 独立 REPL 无 Runtime scope 时回退为不可 Steer 的直接执行） | 租约仅内存、不可恢复；无指标输出；缺少跨边界命令资源分类与自动工作树 |
| 持久化 | `crates/server/src/storage.rs` 在工具批次/轮次边界保存会话快照；`session_inbox` 保存未读输入；子 Agent 每 30 秒保存 | 在途任务、进程、资源队列、审批等待不持久化；重启后事件与工具结果需要重建 |
| 工作树 | `subagent/worktree.rs` 仅显式 `isolation: worktree` 或代理定义开启 | 无自动冲突检测与自动分配；无合并/冲突汇总协议 |
| 指标 | `docs/trajectory-timing.md` 与轨迹记录模型请求时长/TTFT/用量 | 无工具排队/执行、资源竞争、Steer 响应、容量等待指标 |
| 事件 | `crates/server/src/web/tasks.rs` 的 SSE 事件与 `runtime` 快照；实时 `runtime`/`status` 事件（`wait` + `runtime`，按去 elapsed 签名去重）；`/api/runtime/resources` 返回 `{entries, tasks}`；子 Runtime 变更转发到父任务；`tools/progress.rs` 已删除 | 任务级状态变更仍无统一序号与重放协议；`runtime` 事件仅实时不入回放日志；前后端需共享协议版本；历史快照仍作为兜底 |

**当前已完成（本轮工作树，详见 [architecture-runtime.md](architecture-runtime.md)）**：MCP 长任务可见性与停止（`runtime.tasks`、`/api/runtime/resources`、`stop_process` 兼容 `mcp_N`、桌面运行任务菜单）、MCP 请求/任务取消协议、`wait_tasks` 支持 `mcp_N`、`FileOrder`/`FileClaim`（顶层、Code Mode 嵌套、`office_author`）、PostHook 可被 Steer 跳过、Code Mode 500ms 有界 drain、`bash::run_for_user` 接入 Runtime、`Subagents::send/wait` 分离与 `wait_for_background` 合并报告、`Identity`/`wait_priority`、`runtime`/`status` SSE 与 `/api/runtime/resources`、桌面多工作区保护。

**当前验证状态**：编译/构建通过（以最终结果为准），本轮未运行测试；此前 16/16 集成结果为历史结果；`tests/runtime-desktop.test.mjs` 已存在但未运行；调度器专项测试已补齐 18 个但未运行。

## 3. 目标架构

```
用户 / 父 Agent / 其他会话 / HTTP API / SDK
                 │
                 │  Runtime 协议（命令：submit / cancel / wait / withdraw / list）
                 │  事件：task.* / queue.* / recovery.*
                 ▼
        Runtime / Task Manager（每会话视图 + 工作区共享存储）
        ├── 任务注册表：TaskId、状态机、父子关系、取消/等待策略
        ├── 等待与通知：Inbox、wait 原语、完成/失败/取消事件
        ├── 持久化日志：TaskStore（SQLite）+ 输出引用（spill 文件）
        ├── 指标：排队、执行、响应、竞争、恢复
        ├── 工作树分配器：高冲突写入的独立 worktree 租约
        └── 执行器注册表
              ├── ProcessExecutor（Bash/SSH 前台、后台、服务）
              ├── SubagentExecutor（子 Agent Runtime）
              ├── ScriptExecutor（Code Mode 与嵌套调用）
              ├── McpExecutor（只读/写 MCP 调用）
              ├── NetworkExecutor（Web/Chrome/浏览器）
              ├── FileExecutor（Read/Edit/Write/Office）
              └── Wait/ApprovalExecutor（wait_tasks、提问、审批）
                 │
                 ▼
        Tool Dispatcher（PreToolUse → 权限 → 准入 → 执行 → PostToolUse）
                 │
                 ▼
        Resource Scheduler（工作区 / 文件 / 命名资源 / 启动目录）
                 │
                 ▼
        实际文件系统、进程、远端主机、外部服务
```

职责边界：

- **会话 Runtime**：拥有消息收件箱、会话级视图与对话推进边界；不直接执行工具。
- **Task Manager**：拥有任务生命周期、状态机、父子关系、取消/等待语义与事件广播；执行器只负责具体 I/O，不再各自维护配额或状态机。
- **Resource Scheduler**：只做资源声明、公平排队、冲突归因与租约；租约记录归属任务，便于持久化与诊断。
- **TaskStore**：只追加状态转换与任务事件；会话消息历史仍由现有存储负责，二者通过 `session_id`、`call_id`、`turn` 关联。

## 4. 统一任务模型

### 4.1 身份与描述

- **TaskId**：稳定、可持久化、全局唯一（如 `t_<ulid>` 或 `t_<session>-<seq>`）；与模型 `tool_use.id`（`call_id`）区分：一个 `call_id` 可产生一个或多个任务（如 `code` 脚本及其嵌套调用、子 Agent 与其内部调用）。
- **父子关系**：`parent_task` 表示嵌套调用（Code Mode 子调用、子 Agent 内部调用、子 Agent 本身挂在 `agent` 调用下）；顶层任务 `parent_task = null`。
- **TaskKind**：`process`、`background_process`、`service`、`subagent`、`script`、`mcp`、`web`、`browser`、`wait`、`approval`、`office`（可扩展，未知类型按 `external` 处理）。
- **TaskDescriptor**：提交时声明，持久化前对敏感输入做脱敏/摘要：

```rust
pub struct TaskDescriptor {
    pub id: TaskId,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub call_id: Option<String>,
    pub parent_task: Option<TaskId>,
    pub kind: TaskKind,
    pub tool: String,
    pub input_digest: String,          // 用于诊断/去重，不保存密钥
    pub access: Access,                // 复用 workspace 调度声明
    pub cancel: CancelPolicy,          // Cancel / Cooperate / Finish
    pub isolation: Isolation,          // None / Explicit / Auto
    pub background: BackgroundPolicy,  // Foreground / Handoff / Background
    pub durability: Durability,        // Ephemeral / Recoverable / Adoptable
    pub resource_labels: Vec<String>,  // 指标与冲突归因，不含命令原文
    pub created_at: i64,
}
```

### 4.2 状态机

```
            ┌──────────── queued（等待 Hook/权限/资源/容量） ◄──┐
            │                    │                              │
            ▼                    ▼ admitted                     │ handoff / yield / 子任务等待
        cancelled            running ──────────────────────► waiting / background
        （未开始撤销）            │                                │
                                 │ cancel(mode)                   │ 退出/完成/失败/取消
                                 ▼                                ▼
                        cancelling（Cancel/Cooperate/Finish）──► completed / failed / cancelled
                                 │
                                 └─ 硬停止 / 重启恢复 ──► interrupted（带恢复元数据）
```

- `queued`：已登记、尚未真正开始；等待原因可切换（`hook`、`permission`、`resource`、`capacity`、`approval`、`parent`）。
- `running`：已获得资源并开始执行。
- `waiting`：执行器在等待子任务、后台命令或用户输入（如 `wait_tasks`、`ask_user_question`）；不等于资源准入。
- `background`：进程/服务已交接或直接后台运行，任务独立于当前轮次存活。
- `cancelling`：收到取消请求，按策略 `Cancel`（立即停止等待）、`Cooperate`（边界让出）或 `Finish`（完成已开始操作）收敛。
- 终态：`completed`、`failed`、`cancelled`、`interrupted`（重启或硬停止后无法继续）；终态记录 `exit_code`、`result_ref`（输出/spill 引用）、`error`、`duration_ms`。
- 状态转换必须单调；同一任务同一时刻只有一个当前状态，转换附带 `seq` 与 `at`。

### 4.3 等待、取消与完成语义

- **Wait**：`wait(task_ids, mode, timeout_ms)` 是 TaskManager 原语，返回状态快照与终态输出引用；超时、Steer 或等待取消不改变被等待任务的状态。`wait_tasks` 工具变成该原语的薄适配器。
- **Cancel**：`cancel(task_id, CancelPolicy)`；未开始任务直接撤销；运行中任务按执行器策略收敛；重复取消幂等。硬停止由会话取消信号触发，终止前台进程组并撤销未开始任务。
- **完成事件**：任务终态产生一次 `task.completed` / `task.failed` / `task.cancelled` / `task.interrupted`，结果只送达模型一次（与现有 Inbox 报告去重规则一致）；后台任务完成通知由 TaskManager 产生，Inbox 负责在会话空闲时唤醒。
- **容量**：后台命令、子 Agent、脚本嵌套调用的配额统一由 TaskManager 管理；满额时进入 `queued(capacity)` 等待并在释放后重新申请，或按策略明确拒绝（兼容现有行为需版本化配置）。

## 5. 稳定 Runtime 协议

### 5.1 事件信封

所有运行时事件使用统一信封，支持版本、序号、重放与过滤：

```json
{
  "v": 1,
  "seq": 42,
  "at": 1766820000123,
  "session_id": "s_...",
  "type": "task.updated",
  "task": {
    "id": "t_01J...",
    "call_id": "toolu_...",
    "parent": null,
    "tool": "bash",
    "kind": "process",
    "state": "queued",
    "wait": {
      "reason": "resource",
      "resource": "the workspace",
      "owner": "bash #5",
      "background": "shell_2",
      "queued": false
    },
    "elapsed_ms": 420,
    "cancel": "cooperate",
    "background": false
  }
}
```

事件类型（稳定命名，新增字段只追加、不改含义）：

| 类型 | 说明 |
| --- | --- |
| `task.queued` | 任务登记并进入等待；`wait.reason` 给出 Hook/权限/资源/容量/审批/父任务 |
| `task.phase` | 阶段变化（兼容现有 `preparing`/`permission`/`resource`/`running`/`finishing`/`capacity`/`waiting`/`post_hook`） |
| `task.progress` | 输出/进度增量或节流快照（引用 `output_ref` 或增量文本） |
| `task.handed_off` | 前台进程交接后台：`shell_id`、原超时剩余时间、资源守卫仍在 |
| `task.waiting` | 执行器等待子任务/用户输入：`tasks` 或 `question_id` |
| `task.updated` | 状态或元数据变化（轻量快照，便于 UI 增量更新） |
| `task.completed` / `task.failed` / `task.cancelled` / `task.interrupted` | 终态事件，含 `result_ref`、`exit_code`、`error`、`duration_ms` |
| `task.recovered` | 重启后接管/标记任务的结果与建议动作 |
| `queue.changed` | 会话未读消息数或排队消息变化（兼容现有 `queue` 事件） |

终态事件示例：

```json
{
  "v": 1,
  "seq": 57,
  "at": 1766820012000,
  "session_id": "s_...",
  "type": "task.completed",
  "task": {
    "id": "t_01J...",
    "call_id": "toolu_...",
    "tool": "bash",
    "kind": "process",
    "state": "completed",
    "exit_code": 0,
    "duration_ms": 12034,
    "result_ref": "tool-output:abc123",
    "background": true
  }
}
```

### 5.2 命令接口（Rust 草案）

```rust
pub type TaskId = String;

pub enum TaskState { Queued, Running, Waiting, Background, Cancelling, Completed, Failed, Cancelled, Interrupted }
pub enum WaitReason { Hook, Permission, Approval, Resource(ResourceWait), Capacity, ParentTasks(Vec<TaskId>), UserQuestion(String) }
pub enum CancelMode { Cancel, Cooperate, Finish }

pub struct TaskView {
    pub id: TaskId,
    pub call_id: Option<String>,
    pub parent: Option<TaskId>,
    pub kind: TaskKind,
    pub tool: String,
    pub state: TaskState,
    pub phase: Option<Phase>,       // 兼容现有 Runtime 快照
    pub wait: Option<WaitReason>,
    pub elapsed_ms: u64,
    pub background: bool,
    pub cancel: CancelPolicy,
    pub result_ref: Option<String>,
    pub error: Option<String>,
}

pub trait TaskExecutor: Send + Sync {
    fn kind(&self) -> TaskKind;
    /// 开始执行；返回终态或交接为后台的句柄。执行器不再自行维护全局配额。
    async fn start(&self, ctx: TaskContext) -> Result<TaskOutcome, TaskError>;
    /// 按策略取消；Cancel 立即返回，Cooperate 在边界让出，Finish 等待已开始操作完成。
    async fn cancel(&self, ctx: &TaskContext, mode: CancelMode) -> CancelOutcome;
}

pub trait TaskManager: Send + Sync {
    async fn submit(&self, desc: TaskDescriptor, executor: Arc<dyn TaskExecutor>) -> Result<TaskHandle, TaskError>;
    async fn cancel(&self, id: &TaskId, mode: CancelMode) -> Result<TaskView, TaskError>;
    async fn wait(&self, ids: &[TaskId], mode: WaitMode, timeout: Option<Duration>) -> WaitOutcome;
    fn list(&self, filter: TaskFilter) -> Vec<TaskView>;
    fn subscribe(&self, filter: TaskFilter) -> BoxStream<'static, TaskEvent>;
}
```

适配现有代码的要点：

- `Runtime::snapshot()` 保留现有 `{calls, processes, tasks}`（任务摘要另有 `agents`、`wait`）结构，由 `TaskView` 投影生成，直到所有消费者迁移。
- `Phase` 作为 `TaskState` 的兼容子集保留；现有 `OnSteer` 映射为 `CancelPolicy`（`Cancel`→`Cancel`、`Cooperate`→`Cooperate`、`Finish`→`Finish`）；`Phase::PostHook` 的 `steerable` 跳过语义继续由 Dispatcher 统一执行。
- `Shells`、`SubagentRuntime`、`WaitTool`、MCP `Tasks` 的公开工具接口不变，内部改为调用 `TaskManager`；`mcp_N` 先作为 `TaskKind::Mcp` 投影到 `TaskView`，保持 `wait_tasks`、`stopProcess` 与桌面菜单兼容。

### 5.3 HTTP / SDK 协议

在保持现有 `/api/tasks/{id}/...` 与 `RuntimeSnapshot` 兼容的前提下逐步增加：

| 端点（草案） | 说明 |
| --- | --- |
| `GET /api/tasks/{id}/runtime` | 当前任务快照（`TaskView[]` + `processes`），与任务摘要中的 `runtime` 同源 |
| `GET /api/tasks/{id}/runtime/events?after=<seq>` | 运行时事件重放与订阅（SSE 或与任务事件合并）；`seq` 单调，支持 `Last-Event-ID` |
| `POST /api/tasks/{id}/runtime/{task_id}/cancel` `{mode?}` | 按任务 ID 取消；`mode` 缺省使用任务声明策略 |
| `POST /api/tasks/{id}/messages/{message}/withdraw` | 既有撤回接口（已实现） |
| `POST /api/tasks/{id}/processes/{shell_id}/stop` | 既有进程停止接口（已实现） |
| `POST /api/tasks/{id}/runtime/recover` `{task_id, action}` | 重启后对 `interrupted`/`adoptable` 任务执行显式恢复动作（不自动重放副作用） |

SDK 增加 `RuntimeTask`、`RuntimeEvent`、`runtimeEvents()` 订阅与 `cancelRuntimeTask()`；桌面 UI 从轮询任务摘要迁移为事件驱动，保留快照兜底。事件与端点带 `v: 1`，字段只增不改；移除旧字段需经过至少一个兼容版本。

## 6. 高冲突多 Agent 写入的自动工作树

### 6.1 触发条件

自动隔离不是对所有写入默认开启，而是由可解释的冲突信号触发（可通过设置 `worktree.auto_isolation` 控制策略：`off` / `conflict`（默认候选）/ `always`）：

1. 同一工作区在窗口期内有多个 Agent/会话声明写意图（`Workspace`、`File`、有副作用的 MCP/Office）；
2. 同一文件出现连续 `FileTracker` 过期读取、调度冲突拒绝或写后校验失败；
3. 子 Agent 被分配写任务且未显式声明 `isolation`，同时主 Agent 或其他子 Agent 仍可能写入；
4. 用户/上层会话显式要求隔离或批量并行修改。

只读任务、只读子 Agent、非 git 仓库或用户明确要求修改当前工作树（未提交改动可见性敏感）时不应自动隔离；此时继续使用现有调度器排队并给出快速冲突反馈。

### 6.2 分配与生命周期

```rust
pub enum Isolation { None, Explicit, Auto }

pub struct WorktreeLease {
    pub id: LeaseId,
    pub task_id: TaskId,
    pub session_id: String,
    pub repo_root: PathBuf,
    pub dir: PathBuf,
    pub branch: String,       // harness/<agent>-<short-id>
    pub base_commit: String,
    pub owned_by: Owner,      // 进程/任务/会话
    pub created_at: i64,
}

impl WorktreeAllocator {
    async fn lease(&self, req: WorktreeRequest) -> Result<WorktreeLease, WorktreeError>;
    async fn settle(&self, lease: &WorktreeLease) -> SettleReport; // 无改动清理 / 报告分支与改动
    async fn recover(&self, lease: &WorktreeLease) -> RecoveryReport;
}
```

- 从当前 `HEAD`（或 `worktree.base_ref: default` 的 `origin/HEAD`）创建 `harness/<agent>-<short-id>`，放在 `worktree.root`（默认 `~/.harness/worktrees`）的相同子目录；
- 复用现有 `worktree.copy` / `.worktreeinclude`、`symlink_directories`、`setup` 与沙箱约束；
- 每个任务/子 Agent 只持有一个租约；租约随任务持久化，重启后可判断 worktree 归属；
- 结束时：无改动且无后台命令在其中的 worktree 自动清理；有提交或未提交改动则保留并报告分支、文件、提交和审阅/合并方式（不自动合并）；
- 集成阶段检测主分支是否前进、是否存在冲突或 `.git` 锁竞争；需要用户确认合并，或由协调者会话调用显式合并工具；
- 配额与成本：限制同时存在的自动 worktree 数，设置创建/setup 超时，指标记录创建耗时、setup 失败、保留分支数与合并冲突数。

### 6.3 边界与风险

- worktree 只看到已提交文件，不包含主检出的未提交改动；自动隔离可能让模型看不到用户正在编辑的内容，因此需要显式策略与结果提示。
- worktree 共享 `.git`，同时运行 git 命令可能遇到锁文件；需要调度器对 git 元数据操作提供串行或重试策略。
- `node_modules` 等依赖通过 `symlink_directories` 共享，setup 失败要能回退到原工作区或明确失败，不留下半成品租约。
- MCP 服务器是进程级共享资源，仍使用 `Startup` 资源；沙箱未开启时，直接写绝对路径的外部程序仍可能越界，自动隔离不能替代沙箱。
- 分支与 worktree 清理需要所有权记录（复用 `~/.harness/worktree-owners`）并在崩溃后清扫。

## 7. 持久化与可恢复任务状态

### 7.1 存储模型

在现有 SQLite（`crates/server/src/storage.rs`）中增加执行日志表，与消息历史解耦：

```sql
CREATE TABLE runtime_tasks (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL,
  call_id TEXT,
  parent_id TEXT,
  kind TEXT NOT NULL,
  tool TEXT NOT NULL,
  state TEXT NOT NULL,
  phase TEXT,
  wait_json TEXT,
  cancel_policy TEXT NOT NULL,
  isolation TEXT NOT NULL,
  worktree_id TEXT,
  pid INTEGER,
  pgid INTEGER,
  host_started_at INTEGER,
  input_digest TEXT,
  output_ref TEXT,
  exit_code INTEGER,
  error TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  schema_version INTEGER NOT NULL
);

CREATE TABLE runtime_task_events (
  session_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  task_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  type TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (session_id, seq)
);

CREATE TABLE runtime_worktrees (
  id TEXT PRIMARY KEY,
  task_id TEXT,
  repo_root TEXT NOT NULL,
  dir TEXT NOT NULL,
  branch TEXT NOT NULL,
  base_commit TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
```

- 状态转换与对应事件在同一事务中写入（write-ahead 语义）；事件按保留策略裁剪，终态任务保留摘要与输出引用。
- 输出仍写入 spill 文件，任务记录只保存引用与字节范围；重启后可继续读取。
- 命令/输入中的密钥不写入任务记录；只保存摘要与脱敏后的展示文本。
- 持久化策略按 `Durability` 分级：`Ephemeral`（临时查询/可丢弃）、`Recoverable`（重启后报告中断并允许显式继续）、`Adoptable`（本机进程可尝试接管）。

### 7.2 重启恢复

启动时由 `RecoveryManager` 扫描非终态任务：

| 情况 | 处理 |
| --- | --- |
| 本机进程仍存活且 PID/启动时间/命令摘要匹配 | `Adoptable`：重新接管输出文件与退出监控，标记 `recovered`；不重新执行命令、不重置超时 |
| 进程已不存在 | 标记 `interrupted`，生成对应的中断工具结果/报告，修复会话历史中的未完成调用 |
| 子 Agent / Code Mode / MCP / Web 调用 | 无法恢复执行上下文 → `interrupted`；保留已产生的部分输出，报告给父会话；提供显式继续/重试建议 |
| 后台服务 | 若进程可接管则接管；否则报告服务已停止，需要用户/模型显式重启（不自动重放） |
| 未决审批/提问 | 重新发布等待状态或标记 `dropped`（沿用现有用户问题 `dropped` 语义），不自动同意 |
| worktree 租约 | 保留并在报告中给出分支与目录；无改动且无存活进程的租约按清扫规则清理 |
| 会话消息历史 | 沿用现有工具调用配对修复；保证每个 `tool_use` 有且只有一个结果（中断结果或恢复结果） |

恢复动作必须显式：`POST /api/tasks/{id}/runtime/recover` 或恢复界面按钮；不自动重放有副作用的已开始调用。对于可重试的只读调用，可由模型在收到中断结果后自行重试。

### 7.3 崩溃一致性与风险

- SQLite 写放大：只记录状态转换和节流后的进度，不逐字节记录输出；事件与任务表分表并可裁剪。
- 进程接管需要校验 PID 复用（启动时间、进程组、命令摘要），仅本机同用户；SSH 远端进程无法接管，只能标记中断并提示远端可能继续运行。
- 旧版本数据库升级使用 `schema_version` 与 `ALTER TABLE`；读取旧数据时缺少字段按 `ephemeral` 处理。
- 会话快照保存边界与运行时事件边界不同：恢复时以会话消息为准修复历史，以任务日志解释中断原因，避免双重来源冲突。

## 8. 运行时指标

### 8.1 指标定义

| 指标 | 起点 → 终点 | 用途 |
| --- | --- | --- |
| `tool_queue_ms` | 任务登记 → 获得准入 | 总排队时间（可拆 `hook_ms`、`permission_ms`、`resource_wait_ms`、`capacity_wait_ms`） |
| `tool_exec_ms` | 开始执行 → 终态/交接 | 实际执行时间 |
| `handoff_ms` | 收到 Steer/`yield_time_ms` → 交接完成 | 后台交接延迟 |
| `message_response_ms` | 用户 Steer 到达 → 模型首个响应文本或完成边界 | 消息响应体验 |
| `steer_boundary_ms` | Steer 到达 → 当前工具批次结束并发起下一次请求 | 边界收敛时间 |
| `resource_contention_count` / `conflict_refusal_count` | 资源等待/冲突错误计数 | 调度冲突规模 |
| `background_slots_in_use` / `capacity_wait_ms` | 后台槽位占用与等待 | 容量瓶颈 |
| `worktree_setup_ms` / `worktree_merge_conflicts` | 自动工作树创建与合并 | 隔离成本 |
| `recovery_count` / `recovered_interrupted` | 重启恢复 | 持久化效果 |

### 8.2 采集与暴露

- 在 `TaskManager` 状态转换处打点（不散落在各工具），调度器记录等待开始/授予/拒绝，Inbox 记录消息到达，Agent Loop 记录边界与首次响应。
- 指标标签只包含工具名、任务类型、资源类别、会话/项目 ID（可哈希）、状态；不记录命令原文、文件内容或密钥。
- 存储：按会话聚合到 `runtime_metrics`（或现有轨迹事件字段），保留滚动窗口；提供 `GET /api/tasks/{id}/runtime/metrics` 与 SDK 类型；桌面端可在调试面板展示。
- 指标通过事件/日志异步上报，不阻塞工具执行；采样或聚合后再落盘。

## 9. 消除各工具内部剩余调度逻辑

| 当前逻辑 | 位置 | P2 目标 |
| --- | --- | --- |
| 在途任务 `BTreeMap`、`Phase`、`elapsed_ms` | `crates/core/src/runtime/mod.rs` | 迁入 `TaskManager`；`Runtime::snapshot()` 变为投影适配器 |
| `OnSteer` 与执行前 `admission` | `crates/core/src/runtime/dispatcher.rs` | 扩展为 `CancelPolicy` + 任务取消协议；保留 `OnSteer` 兼容映射 |
| 进程生命周期与交接 | `crates/core/src/runtime/process.rs` | 保留为 `ProcessExecutor` 的进程实现；超时、守卫、交接由 TaskManager 记录状态 |
| 每会话 `Semaphore(8)`、命令表、输出缓冲 | `crates/core/src/tools/shells.rs` | 配额与任务记录迁入 TaskManager/ProcessExecutor；`bash_output`/`kill_shell` 只做视图适配 |
| 子 Agent `MAX_RUNNING = 8` 与 `check_capacity` | `crates/core/src/subagent/runtime.rs` | 配额由 TaskManager 统一；子 Agent 作为 `TaskKind::Subagent` 登记，保存记录迁入 TaskStore |
| Code Mode 自建并发/超时/Steer 停止循环 | `crates/core/src/tools/code/mod.rs` | 脚本作为 `ScriptExecutor` 任务；嵌套工具调用登记父子任务；超时为任务 deadline |
| `wait_tasks` 自建超时与 Steer 循环 | `crates/core/src/tools/wait.rs` | 薄适配 `TaskManager::wait`；等待事件进入统一协议 |
| `bash::run_for_user` 直接 `scheduling::acquire`（**已部分落地**：接入 `runtime::call`/`runtime::acquire`；CLI 独立 REPL 无 Runtime scope 时回退不可 Steer 的直接执行） | `crates/core/src/tools/bash.rs` | 通过统一任务上下文进入 Dispatcher/Scheduler，保证诊断、指标、取消一致 |
| `FileOrder`/`FileClaim` 同文件依赖 | `crates/core/src/runtime/mod.rs`、`tools/code/mod.rs`、`tools/office_author/mod.rs` | **已落地**（顶层、Code Mode 嵌套按脚本提交顺序、`office_author` 输出）；剩余：`code` 动态写与同批顶层 `edit`/`write` 的跨边界声明与自动工作树隔离 |
| Runtime 推送、Identity 与 wait_priority | `crates/core/src/runtime/mod.rs`、`crates/server/src/web/{tasks.rs,mod.rs}` | **已落地**（`runtime`/`status` SSE、`/api/runtime/resources`、`Identity`、`wait_priority`）；剩余：统一任务事件序号/重放、协议版本与持久化 |
| 审批/提问等待状态 | `crates/core/src/tools/question.rs`、`security/permissions.rs` | 作为 `WaitReason::Approval` / `UserQuestion` 的任务等待；取消/撤回统一处理 |
| MCP `Tasks` 局部表、`mcp_N` 与逐调用任务 | `crates/core/src/extensions/mcp.rs` | **已落地**：`readOnlyHint` 缺失按写、可取消请求、只读任务 `CancelOnDrop`、写任务托管 `mcp_N`、`Tasks::stop/stop_all/snapshot`、Runtime 快照与桌面可见性；**剩余**：迁入统一 TaskManager/TaskStore，登记任务恢复语义（`interrupted`） |
| Chrome/浏览器与 Office 的逐动作 `Access` | `crates/core/src/chrome/tools.rs`、`tools/office_author/mod.rs` | 资源声明保留在工具，执行与取消/恢复状态迁入 TaskManager |
| 排队消息的 `Vec` 与锁 | `crates/server/src/web/tasks.rs` | 以 Inbox 为唯一消息来源；持久化仍走 `session_inbox`，事件由统一协议产生 |
| `acquire_within` / `acquire_observed` 与内存租约 | `crates/workspace/src/scheduling.rs` | 租约关联 `TaskId` 并可持久化；保留公开 API 兼容 |
| 子 Agent 定期保存记录 | `crates/core/src/subagent/runtime.rs` | 任务状态写入 TaskStore；对话记录继续随会话保存 |

迁移顺序建议从「薄适配」到「深改造」：先迁移 `wait_tasks`、审批等待、`bash::run_for_user`，再迁移后台命令/进程表与子 Agent，最后迁移 Code Mode、MCP、Web/Chrome 与 Office，避免一次性改动过多路径。

## 10. 分阶段路线

### P2.0 契约与观测基线（不改行为）

- 定义 `TaskId`、`TaskDescriptor`、`TaskState`、`TaskEvent`、`CancelPolicy`、`WaitReason` 与协议版本；写协议 JSON Schema 与兼容矩阵。
- 在现有 `Runtime`、`Scheduler`、`Shells`、`SubagentRuntime`、`WaitTool`、`Code`、Inbox 处加时间戳打点，先产出只读指标，不改调度行为。
- 用现有运行时测试（此前 16 项为历史结果；`tests/runtime.test.mjs` 与已创建但未运行的 `tests/runtime-desktop.test.mjs`）做快照等价性基线（只新增测试代码，不运行本轮）。
- 退出标准：协议文档评审通过；现有 `RuntimeSnapshot` 可由新 `TaskView` 无损投影；指标不改变行为。

### P2.1 统一任务管理器与协议（核心收敛）

- 引入 `TaskManager`、`TaskExecutor` 注册表与内存 `TaskStore`；迁移 `wait_tasks`、审批/提问等待、`bash::run_for_user`（已接入 Runtime，后续接入统一任务上下文）。
- 迁移进程执行器与后台配额：`Shells` 的 8 槽、输出缓冲、`bash_output`/`kill_shell` 视图保留，内部状态由 TaskManager 持有。
- 迁移子 Agent、Code Mode 与 MCP `Tasks` 表（`mcp_N`）的任务登记、父子关系、取消/等待事件；统一 `task.*` 事件到任务 SSE 或新端点，保留现有 `runtime`/`status` 事件与旧 `runtime` 快照作为投影输出。
- 退出标准：所有长执行工具都能在统一快照中查询到任务；取消/等待/完成事件可由事件流重放；旧 API/SDK/UI 行为不回归；新增任务协议测试通过。

### P2.2 持久化与重启恢复

- 新增 SQLite 表与 `TaskStore` 持久化适配；后台输出改为文件引用；状态转换事务写入。
- 启动 `RecoveryManager`：进程接管（PID/启动时间校验）、`interrupted` 标记、历史修复、worktree/服务/审批恢复；新增恢复 API 与界面提示。
- 退出标准：模拟崩溃/重启后，未完成调用都有合法结果；可接管进程不重复启动；有副作用调用不自动重放；旧数据库可升级。

### P2.3 高冲突写入自动工作树

- 实现冲突检测器与 `WorktreeAllocator`，从 `conflict` 策略开始（可关闭）；复用现有 worktree 创建/清理/所有权逻辑。
- 将自动隔离任务接入 TaskManager 与持久化租约；报告分支、改动、冲突与合并建议。
- 退出标准：多 Agent 并发写同一工作区时可按策略自动隔离且不丢失改动；失败/重启后 worktree 可清扫；git 锁竞争有明确反馈。

### P2.4 清理与默认化

- 移除 `Shells` 独立信号量、子 Agent 独立容量检查、`wait`/`code` 自建循环和直接调度器调用；统一指标暴露与导出。
- 新协议/持久化/自动隔离经过一个兼容版本后默认开启；保留旧字段只读兼容与回滚开关。
- 退出标准：各工具不再持有重复调度状态；指标可回答排队/执行/响应/竞争问题；全量验收与真实模型验证通过。

## 11. 涉及文件

- 核心：`crates/core/src/runtime/{mod.rs,dispatcher.rs,process.rs}`（新增 `task.rs`、`store.rs`、`executor/*.rs`、`recovery.rs`、`metrics.rs` 等）
- 工具与扩展：`crates/core/src/tools/{shells.rs,bash.rs,ssh.rs,wait.rs,code/mod.rs,question.rs,office_author/mod.rs}`、`crates/core/src/extensions/mcp.rs`、`crates/core/src/chrome/tools.rs`
- 子 Agent：`crates/core/src/subagent/{runtime.rs,worktree.rs,mod.rs}`
- 调度：`crates/workspace/src/scheduling.rs`
- 服务端：`crates/server/src/web/{tasks.rs,mod.rs}`、`crates/server/src/storage.rs`
- SDK 与桌面：`packages/sdk/src/client.ts`（及事件类型）、`apps/web/src/{runtime.ts,main.tsx,Conversation.tsx,SubagentTree.tsx}`
- 测试与文档：`tests/runtime.test.mjs`、`tests/steering.test.mjs`、`tests/runtime-desktop.test.mjs`（已创建、未运行）、调度器专项测试（`crates/workspace/src/scheduling.rs`，新增 18 个、未运行）、新增 `tests/runtime-protocol.test.mjs`、`tests/runtime-recovery.test.mjs`、`tests/runtime-worktree.test.mjs`；`docs/architecture-runtime.md`、本文档

## 12. 迁移风险与应对

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 协议/字段变更破坏 SDK、桌面 UI 或外部脚本 | 消费者解析失败或误判状态 | 版本号 + 只增字段；旧 `runtime` 快照由新视图投影；兼容期至少一个版本；特性开关回滚 |
| 状态机与现有 `Phase` 语义不一致 | 等待原因显示错误、取消误判 | 先做投影等价测试；`Phase` 作为兼容子集；明确 `waiting`/`capacity`/`resource` 的映射 |
| 进程接管误判（PID 复用、不同用户、跨平台） | 接管错误进程或误杀 | 校验启动时间、进程组、命令摘要、用户与平台；仅本机；失败一律标记 `interrupted` |
| 重启后重复执行有副作用的调用 | 外部系统产生重复写入 | 不自动重放；记录 `input_digest` 与幂等键建议；恢复需显式确认 |
| 自动工作树看不到未提交改动或 setup 失败 | 模型基于旧内容工作、任务失败 | 默认 `conflict`/可关闭；非 git 或脏工作区保守处理；失败回退并明确报告；不自动合并 |
| worktree 共享 `.git` 锁竞争、分支/目录残留 | git 命令失败、磁盘占用 | 调度器对 git 元数据操作串行/重试；租约持久化与启动清扫；保留分支报告 |
| 集中配额改变现有行为（满额拒绝 vs 等待） | 工具调用超时或阻塞 | 按任务类型保留策略并版本化；容量等待可被 Steer/Stop 撤销；指标监控等待时长 |
| SQLite 写放大、事件表增长、锁竞争 | 性能下降、事件丢失 | 只写状态转换与节流进度；事件裁剪与归档；异步/批写；WAL 与单写者 |
| 移除工具内部逻辑回归特殊语义 | Code Mode 线程亲和、MCP readOnlyHint、SSH 远端脱离、Chrome 会话绑定等被破坏 | 适配器保留原执行器；逐工具迁移并对比旧测试；先只读迁移再删除旧路径 |
| 指标泄露敏感信息或开销过大 | 隐私问题、性能影响 | 只记录标签与聚合值；不存命令/文件内容；异步聚合与采样 |

## 13. 验收方案（仅设计，不执行）

- **协议测试**：`tests/runtime-protocol.test.mjs`：任务提交/阶段/等待/取消/终态事件的序号单调、字段稳定、重放一致；旧 `runtime` 快照与 `TaskView` 投影等价。
- **生命周期测试**：扩展 `tests/runtime.test.mjs`：统一任务 ID 下的后台交接、容量等待/撤回、父子任务取消、硬停止后历史修复与未读消息保留。
- **恢复测试**：`tests/runtime-recovery.test.mjs`：在状态转换后注入进程退出并重启服务，验证 `Adoptable` 接管不重跑、`Recoverable` 标记中断、未决审批恢复/丢弃、worktree 清扫、有副作用调用不自动重放。
- **工作树测试**：`tests/runtime-worktree.test.mjs`：多 Agent 并发写同一文件触发自动隔离、分支/改动报告、冲突与合并失败路径、清理与崩溃清扫。
- **指标测试**：用受控延迟的模拟执行器验证 `tool_queue_ms`、`tool_exec_ms`、`message_response_ms`、`resource_wait_ms`、`capacity_wait_ms` 的起止点与标签。
- **回归**：现有 `tests/steering.test.mjs`、`tests/runtime.test.mjs`、`tests/runtime-desktop.test.mjs` 及全量 `pnpm test:desktop`（真实 Electron + Rust + 本地模拟模型；`test:desktop` 已包含 `runtime.test.mjs`、`runtime-desktop.test.mjs`、`archived-sessions.test.mjs` 等）；真实付费模型验证单独执行，不作为 CI 必需项。以上测试本轮均未运行。

## 14. 未决问题

1. **TaskManager 的归属**：每个会话一个实例共享工作区 TaskStore/Scheduler，还是每个工作区后端一个全局 TaskManager、会话只是视图？涉及跨会话查询、配额归属和锁粒度。
2. **协议端点形态**：运行时事件合并进现有 `/api/tasks/{id}/events` SSE（新增事件类型）还是独立 `/runtime/events` 流？合并可减少连接，独立便于版本化与重放。
3. **后台配额范围**：8 槽保持每会话，还是允许工作区级总量与按项目分配？子 Agent、后台命令、脚本嵌套调用是否共享同一配额池？
4. **自动工作树默认策略**：`conflict` 触发的具体阈值与冷却窗口；是否默认开启；用户如何覆盖「必须在当前工作树修改」的意图；自动合并是否永远需要显式确认。
5. **重启接管范围**：是否只接管本机可验证的后台进程，还是对 `service` 提供更积极的重启/健康检查；SSH 远端进程如何呈现「可能仍在运行」。
6. **持久化保留与隐私**：任务事件保留多久、是否加密、命令摘要/输出引用如何脱敏、是否允许导出。
7. **Stop 的边界**：当前硬停止保留后台进程与后台子 Agent；是否需要「停止并清理所有后台任务」的显式选项，以及子 Agent 前台等待被硬停止时是否始终停止子 Agent。
8. **指标导出**：只保存在会话/轨迹内，还是提供工作区级汇总与外部导出；是否需要采样开关。
9. **审批/提问建模**：作为独立任务类型还是 `waiting` 原因；与现有权限/提问事件如何避免双写。
10. **MCP 写操作恢复**：无法确认外部服务是否已执行时，统一标记 `interrupted` 并让模型/用户决策，还是支持服务器声明的幂等键与查询能力。
11. **跨边界文件声明**：`code` 动态写入与同批顶层 `edit`/`write` 的声明顺序如何补齐（静态分析脚本中的文件参数、要求脚本集中写入，或由自动工作树隔离消化）？
12. **MCP 局部任务表的迁移边界**：`Tasks` 表先投影进 TaskManager，还是直接与后台命令/子 Agent 共用配额与持久化；`tasks/cancel` 协作取消的结果如何纳入统一终态事件。
