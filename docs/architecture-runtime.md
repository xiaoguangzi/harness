# 运行时、调度与生命周期架构

本文记录当前工作树中已完成的重构：把**对话推进**、**任务执行**、**资源所有权**三个生命周期分开，并用统一的运行时视图、工具调度器、进程管理器和资源调度器替代分散在各工具里的超时、中断和互斥判断。P2 长期设计（统一任务管理器、稳定协议、自动工作树、可恢复状态与指标）见 [p2-runtime-roadmap.md](p2-runtime-roadmap.md)。

## 1. 目标与总体结构

重构前，一次模型请求、一批工具调用、一个运行中的进程和一把工作区资源锁绑在一起：任何一件没有结束，其他事情都可能一直等待（例如一条两分钟的编译命令会挡住模型读取消息、子 Agent 下一步、父 Agent 改文件或其他会话）。现在三者的生命周期独立：

- **对话推进**由 Agent Loop 负责：模型请求、上下文、历史、消息队列。
- **任务执行**由每个会话的 Runtime 与工具调度器负责：登记调用、准入、中断策略、进程表、后台容量。
- **资源所有权**由工作区共享的 Resource Scheduler 负责：工作区、文件、命名资源、启动目录的互斥与公平排队。

```
用户 / 父 Agent / 其他会话 / HTTP API / SDK
                  │  Queue · Steer · Stop · Wait · Withdraw
                  ▼
        Agent Runtime（每会话独立）
        消息队列（Inbox）· 任务表 · 进程表 · 等待/完成通知
                  │
                  ▼
        Agent Loop（模型请求、上下文、历史）
                  │
                  ▼
        Tool Dispatcher（钩子、权限、准入、中断策略）
                  │
     ┌────────────┼──────────────┬───────────────┐
     ▼            ▼              ▼               ▼
 文件工具     进程管理器      子 Agent Runtime   外部工具
 Read/Edit   Bash · SSH     agent / wait      MCP · Web · Code
     │            │              │               │
     └────────────┴──────────────┴───────────────┘
                  │
                  ▼
     Resource Scheduler（工作区 / 文件 / 命名资源 / 启动目录）
                  │
                  ▼
          实际文件系统、进程、远端主机与外部服务
```

所有 Agent 共用一套调度规则；每个会话有独立的运行状态和消息队列；同一工作区共享资源调度器。

### 1.1 模块位置

| 模块 | 位置 | 职责 |
| --- | --- | --- |
| 会话 Runtime | `crates/core/src/runtime/mod.rs` | 每会话的控制面：消息收件箱、在途调用任务表、阶段快照、同文件批次依赖、Steer 边界等待 |
| 工具调度器 | `crates/core/src/runtime/dispatcher.rs` | 工具准入、资源申请、中断策略（`OnSteer`）与执行前撤销 |
| 统一进程管理 | `crates/core/src/runtime/process.rs` | Bash 与 SSH 共用的单一进程生命周期、超时、进程组、沙箱、资源守卫与后台交接 |
| 资源调度器 | `crates/workspace/src/scheduling.rs` | 跨会话共享的资源声明、原子申请、公平队列、冲突归因与快速反馈 |
| 批量工具执行 | `crates/core/src/agent/calls.rs` | 一次模型响应中的工具调用：PreToolUse、权限、并发准入与执行、PostToolUse、按原始顺序返回 |
| 消息队列 | `crates/core/src/agent/inbox.rs` | 用户消息（Queue/Steer）、撤回、后台报告与唤醒 |
| 后台命令表 | `crates/core/src/tools/shells.rs` | 每个会话的后台命令集合、8 槽容量、输出缓冲、`bash_output` / `kill_shell`、退出通知 |
| 子 Agent 运行时 | `crates/core/src/subagent/runtime.rs` | 前台/后台子 Agent、后续追问、停止、报告到父收件箱 |
| Web 任务与事件 | `crates/server/src/web/tasks.rs` | 任务状态、消息投递模式、排队消息、进程停止、Runtime 快照与 SSE 事件 |
| SDK 与桌面 UI | `packages/sdk/src/client.ts`、`apps/web/src/runtime.ts` | Runtime 类型、投递/撤回/停止接口、阶段到等待原因的映射 |

## 2. 消息控制：Queue、Steer、Stop

三种操作的语义明确区分，均由 Runtime / Inbox 处理，不直接操作模型请求或进程：

| 操作 | 语义 | 生效时机 | 对在途执行的影响 |
| --- | --- | --- | --- |
| **Queue**（`delivery: "queue"`） | 排队：当前工作继续，到自然边界再读取消息 | 当前工具批次完成、模型回复结束或下一轮请求前 | 不请求提前边界，不打断当前工具或模型请求 |
| **Steer**（`delivery: "steer"`，默认） | 追加：尽快让当前执行到安全边界处理新指令 | 立即请求边界；消息需存活 350ms 宽限期（用于撤回；仅 `yield_requested` 的进程/协作工具让出使用，执行前准入与 Hook 边界不设宽限期，Steer 到达即响应） | 前台命令转入后台并返回 `shell_id`；脚本停在该命令处；未完成的模型请求在 1 秒宽限期后放弃，带上消息重新请求；已发出的其他操作按各自中断策略继续或结束 |
| **Stop**（`/cancel`、Ctrl-C、桌面停止） | 停止：取消当前轮次，终止前台执行并修复历史 | 立即取消当前 turn future | 前台进程组被终止；未开始的任务撤销；历史修复为合法消息序列；未读的排队消息保留（CLI 放回输入框）；后台命令与后台子 Agent 不因此被杀死，需显式停止 |

补充规则：

- 模型请求仍保持**单会话串行**：一次只有一个模型请求；Steer 不会在当前工具批次产出完整结果集合之前发起新的模型请求。
- 未读消息可**撤回**（CLI 输入框按 ↑；桌面端撤回按钮；`POST /api/tasks/{id}/messages/{message}/withdraw`）。撤回会取消它触发的等待；若消息已进入模型历史则撤回失败。
- 等待中的权限确认、资源申请、前置 Hook 属于「尚未开始执行」，`runtime::admission` 直接监听 `steering()`、不设 350ms 宽限期，Steer 到达即撤销（返回“未运行”结果，不会执行工具）；开始执行后的行为由工具的中断策略决定。
- 桌面端 Enter 发送 Steer，Option+Enter 发送 Queue；CLI 默认 Steer。排队消息在任务摘要的 `queued` 中列出，带 `delivery` 字段。
- 后台子 Agent 的完成报告、后台命令的退出通知进入父/所属会话的 Inbox：空闲时开始一轮，忙碌时随下一次请求送达；每份报告只送达一次。

## 3. 统一工具调度

一次模型响应中的每个工具调用都经过统一流程：

1. **登记任务**：在会话 Runtime 中登记调用（`id`、模型 `call_id`、工具名、父任务、阶段、开始时间），实时状态不依赖 Agent 互斥锁。
2. **PreToolUse 钩子**：在准入前执行；等待慢 Hook 属于可撤销的未开始状态，不阻塞同批独立工具。
3. **权限检查**：等待用户审批同样可撤销；撤销时清理审批状态，不会在之后偷偷放行。
4. **资源准入**：由 Tool Dispatcher 按工具声明的 `Access` 申请资源；等待时记录占用者、是否后台持有、是否排队，供 Runtime 快照和冲突提示使用。
5. **实际执行**：交给工具处理器（文件工具、进程管理器、子 Agent、外部工具）。
6. **PostToolUse 钩子**：执行后运行；结果仍按模型声明的调用顺序组装。
7. **返回结果**：结果完成后立即以调用 ID 配对推送给前端/事件流，但模型收到的是完整批次、按原始顺序排列的结果集合。

并行与顺序规则：

- 同批独立工具可并行推进；某工具等待权限、资源或慢 Hook 时，其他无依赖工具仍可执行。
- 同一文件的连续 `edit` / `write` 由 `FileOrder` / `FileClaim` 在模型声明顺序下登记依赖，保留声明顺序（顶层调用、Code Mode 嵌套按脚本提交顺序、`office_author` 输出；详见 3.1）；不同文件可并发。
- 尚未真正开始的工具（等待锁、等待审批、等待前置 Hook）可直接撤销。
- 结果完成后先流式展示，最终仍形成完整工具结果集合，保证模型上下文、工具结果与消息顺序正确。

### 3.1 同文件声明顺序（FileOrder / FileClaim）

- 每个工具批次通过 `runtime::file_order()` 共享一个 `FileOrder`（`crates/core/src/runtime/mod.rs`）；`Batch::schedule(id, tool, files, progress, run)` 在钩子与权限之前为调用登记同文件前驱链，并在 `ORDER.scope(order, ...)` 内执行。
- `FileClaim` 的 `ready()` 在前驱未完成时把调用阶段设为 `Phase::Waiting { tasks }`，前驱释放时唤醒后继；调用被 drop 时释放后继，不遗留依赖。
- 顶层调用通过 `ToolRegistry::file_writes(name, input)` 取文件声明；默认由 `Tool::access` 的 `Access::File(key)` 得到。`office_author` 仅为会写交付物的 `run` / `pack` 声明 `output_path`（经 `scheduling::file_access` 归一化为文件键）。
- Code Mode 的嵌套调用与所在批次共享同一个 `FileOrder`：脚本提交调用时立即 `order.claim(...)`，因此同一文件的多个嵌套 `edit` / `write` 按**脚本提交顺序**串行，即使脚本并发发起多个调用（`Promise.all`）也不会打乱。
- **跨边界顺序**。脚本只继承之前的写入依赖。后续顶层文件写入和后续脚本的嵌套写入都等待前面的脚本结束，避免动态目标先后颠倒或依赖自身。这样可能延迟实际目标不同的写入，读取和命令仍可并发。

### 3.2 执行后钩子可被 Steer 跳过（steerable / Phase::PostHook）

- `runtime::steerable(phase, future)`（`crates/core/src/runtime/dispatcher.rs`）把调用阶段设为 `Phase::PostHook`，在钩子 future 与新的 Steer 请求之间 select：钩子先完成则返回结果；Steer 先到达则返回 `None`，跳过钩子。
- **不设宽限期**：`steerable` 与 `admission` 一样直接监听 `runtime::steering()`，不经过 `yield_requested` 的 350ms 宽限期——Hook 边界是安全工具边界，Steer 一到达就立即跳过。350ms 宽限期只用于运行中进程/协作工具的让出（以及撤回窗口）。如果 Steer 随后被撤回，已经跳过的 Hook **不会恢复**，已经执行的工具结果保留并附跳过说明；已经完成的 Hook 结果照常返回。
- 被跳过的是执行后分支：`PostToolUse`、`PostToolUseFailure`、`PermissionDenied` 与批次的 `PostToolBatch`。已经执行的工具结果始终保留，只在结果文本后附加跳过说明，不会把已完成的调用当作未发生：
  - `PostToolUse` / `PostToolUseFailure`：`The {event} hook was skipped because a new instruction arrived after the call finished. The result above stands.`
  - `PermissionDenied`：`The PermissionDenied hook was skipped because a new instruction arrived.`
  - `PostToolBatch`：`The PostToolBatch hook was skipped because a new instruction arrived.`
- `PermissionDenied` 与 `PostToolBatch` 以独立的 `runtime::call("", ..)` 登记，仍按任务阶段展示在 Runtime 快照中；跳过钩子不会丢弃工具结果，也不会阻塞模型读取 Steer 消息。
- 嵌套调用的 PostToolUse 同样经过 `steerable`；跳过说明随该调用的输出返回给脚本/模型。

### 3.3 中断策略

每个工具声明 `on_steer()` 返回的策略（`crates/core/src/runtime/dispatcher.rs` 的 `OnSteer`），未知工具默认 `Finish`：

| 策略 | 语义 | 当前工具 |
| --- | --- | --- |
| **Cancel** | 停止等待并返回中断结果；只读操作可安全丢弃 | `read`、`grep`、`glob`、`web_fetch`、`deepseek_search` / `deepseek_fetch`、只读 MCP 工具（`readOnlyHint`） |
| **Cooperate** | 在合适的执行边界主动让出；由处理器保留进程、子 Agent 或脚本状态 | `bash`、`ssh`、`code`、`agent` / `message_agent` / `stop_agent`、`wait_tasks`、`ask_user_question` |
| **Finish** | 完成已开始的操作后返回，不丢弃已产生副作用的调用 | `edit`、`write`、有副作用的 MCP 工具、默认策略 |

策略只声明一次，由统一调度器执行；新增工具无需在工具内部重复实现超时、让出或互斥逻辑。

- **执行前撤销**：`runtime::admission` 直接监听 `runtime::steering()`、不设 350ms 宽限期，在 Steer 到来时立即撤销尚未开始的阶段，返回“未运行：收到新指令，请先阅读再决定是否仍需要此调用”；已开始的执行再按本表的中断策略处理。
- **执行中 Cancel**：调度器停止等待，返回中断结果；不会把已开始的写操作当作未发生。
- **执行中 Cooperate**：处理器在边界让出。例如 Bash/SSH 把前台进程交接为后台并返回 `shell_id`；`code` 脚本在边界停止并阻止后续副作用；`agent` 结束等待但子 Agent 继续运行；`wait_tasks` 结束等待但后台任务继续。
- **执行中 Finish**：进入 `finishing` 阶段，等待已开始的写入或外部调用结束再返回结果。
- **硬停止**：取消当前轮次 future，由 drop 触发前台进程组终止、未开始调用撤销与历史修复；后台进程表与后台子 Agent 独立存活。

### 3.4 Code Mode 的 Steer 与嵌套调用

- `code` 声明 `OnSteer::Cooperate`、`Access::Concurrent`，最多同时推进 16 个嵌套调用；每个嵌套调用经 `run_nested` 走与顶层相同的钩子、权限、资源准入与追踪。
- 收到 Steer 时：设置停止标志，关闭脚本回复通道，停止接受新的嵌套调用；尚未开始的调用不再启动。脚本线程有 `STEER_STOP_GRACE = 500ms` 的有界时间回应停止。
- 已准入的调用提供完成结果或后台句柄。嵌套 MCP 写入遇到 Steer 可把同一个请求 future 和资源守卫交给会话，不重发。500 毫秒仅限制脚本线程的退出等待。
- 脚本被 drop（Stop/硬停止）时 `StopOnDrop` 置停止标志；已开始的嵌套调用仍按进程/资源策略收敛，未被脚本等待的结果由调度器按原规则结束。

## 4. 独立进程生命周期

Bash 与 SSH 共用 `crates/core/src/runtime/process.rs` 的单一进程生命周期。一个进程从启动到结束只有一份所有权，交接给后台时不会重启、不会重新计算超时、不会丢失进程组、沙箱或资源守卫。

### 4.1 前台执行、主动让出与自动交接

- `bash` 前台调用正常等待退出或超时；`timeout_ms` 默认 120000，最大 600000。
- `yield_time_ms`（仅前台，1..600000）让命令在指定时间后提前返回一个 `shell_id` 和当前输出，命令继续在后台运行，**保留原始超时截止时间**。
- 参数校验：`timeout_ms: 0` 直接报错 `timeout_ms must be greater than zero`；省略默认 120000，超过上限按 600000 处理；`yield_time_ms` 仅前台且必须在 1..=600000；`resource` 必须非空、≤200 字节、无首尾空白且不能以 `file:` 开头；`background_kind: "service"` 必须有非 workspace 的显式 `resource`。
- 收到 Steer 时，前台 Bash/SSH 自动交接为后台（`Outcome::Background`），返回 `shell_id` 和已产生的输出，并提示模型不要重复执行，用 `bash_output` / `wait_tasks` 继续读取。
- 交接保留：原进程与进程组、stdout/stderr 输出捕获与 spill 文件连续性、沙箱守卫、原超时 deadline、资源调度守卫（`Guard::held_in_background` 标记为后台持有，供冲突归因使用）。
- 进程正常退出时释放进程组所有权（允许命令有意启动的脱离任务继续）；被杀死或超时时终止整个进程组。
- CLI 的 `!command` 也通过会话 Runtime 登记调用和资源归属。它等待前台结果或 Ctrl-C，后台资源冲突仍在约一秒内反馈。

### 4.2 后台命令与容量

- `bash` 的 `run_in_background: true` 立即返回 `shell_1` 形式的 ID；`background_kind` 为 `task`（默认，有限工作，阻止任务完成）或 `service`（常驻服务，必须显式声明 `resource`，如 `service:web`，不阻止任务完成）。
- `bash_output` 返回自上次查看以来的增量输出（stdout+stderr，最新 30000 字节；内存窗口保留最新 1 MB）；超过 1 MB 时完整输出同步写入私有日志文件（上限 64 MB，写失败时标记并退回内存窗口）；`kill_shell` 停止命令及其启动的进程。保留最近 **16** 条已结束命令（`MAX_KEPT = 16`）供读取，超出时淘汰最旧的已结束命令。
- 每个会话最多同时运行 **8** 个后台命令（`runtime/executor.rs` 的进程配额）。前台命令因 Steer 或 `yield_time_ms` 交接时若 8 槽已满，进入 `capacity` 阶段等待空位，槽位释放后重新申请；若等待期间 Steer 消息被撤回，撤销的是交接而不是命令。直接 `run_in_background` 启动在已满时会被拒绝并提示先停止一个。
- 后台命令自行退出时通过 Inbox 报告给模型（空闲时开始一轮，忙碌时随下一次请求送达），同时经 `Shells::attach_runtime` / `Shell::notify_runtime` 触发 `runtime.changed()`，使任务摘要与 SSE 无需轮询即可更新。`wait_tasks` 等待一个或多个后台命令（`shell_N`）、子 Agent 或 MCP 长任务（`mcp_N`），支持 `mode: any/all`（`timeout_ms` 默认 300000，限制 10000–600000）；取走结果时对相应完成报告做一次性确认。超时、Steer 或中断等待都不会杀死后台任务。
- 用户停止：`/stop shell_1`、桌面运行任务菜单的停止按钮、`POST /api/tasks/{id}/processes/{shell_id}/stop`（该端点也接受 `mcp_N`）。`Shells::stop` / `stop_all` 与 `stop_for_user(id, wake)` 以 `wake = true` 推送 `<shell-notification>`，空闲任务会因此开始一轮，忙碌任务在下一步读取；停止请求唤醒 watcher 让进程组被杀并排空管道后再通知，避免丢失输出。`/clear`、`/resume`、删除桌面任务或退出会杀掉该会话的后台命令。
- 后台命令持有其资源守卫直到退出或被停止。若命令确实可能继续修改整个工作区，仍持有对应工作区资源；直接释放会导致文件覆盖、编译读取半成品或检查点失效。

### 4.3 子 Agent 消息投递与等待分离

- `message_agent` 把「投递消息」和「等待结果」分开（`Subagents::send` / `Subagents::wait` 独立）：对运行中的子 Agent 发送消息加入其 Inbox（`delivery: steer` 默认，在下一次安全边界读取；`delivery: queue` 在自然轮次边界读取），不结束运行；对空闲的子 Agent 启动新一轮。`run_in_background` 只返回句柄（新启动的 run 或已在运行的 run），不等待报告；前台调用等待 `wait`，父 Agent 的新输入（`input_wanted`）只结束等待而不终止子 Agent（`WaitOutcome::Detached`），子 Agent 继续运行，报告随后进入父 Inbox；取消父轮次只停止被等待的 run。
- 子 Agent 的 Runtime 带 `Identity { session, task: 父任务数字 ID, agent: 子 agent_id, agent_type }`，资源冲突与等待归因因此能指向父任务和具体子 Agent；子 Runtime 通过 `on_change` 把变化转发到父 Runtime 的 `changed()`，父任务摘要的 `runtime.agents` 列出运行中或仍有活动工作的子 Agent（`{id, agent_type, status, runtime, wait}`）。
- 子 Agent 一轮结束后先由 `wait_for_background` 等待自己所有后台工作（`runtime.shells` 的后台命令与 MCP 长任务 `mcp::tasks_for` 的运行项）全部完成，再把多份完成报告合并进同一次模型请求，而不是每完成一个任务就唤醒一轮；父 Agent 的 Steer 消息（`inbox.input_wanted()`）会提前结束等待，Queue 消息和报告不会，且后台工作继续运行。

### 4.4 MCP 长写任务托管与只读取消

- **只读判定**：只有 `annotations.readOnlyHint: true` 的工具视为只读；`readOnlyHint` 缺失或不可信时按写工具处理（`read_only()` 为 false）。只读工具的 `OnSteer` 为 `Cancel`、`Access` 为 `Concurrent`；写工具为 `Finish`、`Startup`。
- **可取消请求**：`tools/call` 通过 `PendingCall` 持有 `send_cancellable_request` 的请求句柄。等待被放弃（只读调用被 Steer 取消、或超时）时发送 `notifications/cancelled` 并丢弃响应等待器；直接 drop rmcp 的 future 不会做这两件事。连接断开时只读调用重连并重试一次，写调用不重试（可能已经生效）。
- **只读服务器任务**：服务器声明 MCP Tasks 扩展（SEP-2663，`io.modelcontextprotocol/tasks`）并以任务响应只读调用时，`await_read_task` 在 `CALL_TIMEOUT` 内轮询内联等待，使用 `CancelOnDrop`：等待被放弃（Steer、超时或 InputRequired）时向服务器发送 `tasks/cancel`。
- **写任务托管**：写工具的 `tools/call` 返回 `CreateTaskResult` 后交给所属会话的 `Tasks` 表托管为 `mcp_N`：调用立即返回句柄与 `wait_tasks` 提示，后台轮询 `tasks/get`；资源守卫移入任务并标记 `held_in_background("mcp_N")`，在任务结束前一直持有。完成/失败/取消/停止时写入结果状态、释放守卫、向 Inbox 推送 `<mcp-task-notification>` 并触发 `runtime.changed()`。`Tasks` 保留最近 16 条已结束任务（`MAX_KEPT = 16`），会话关闭/`Drop` 时 `stop_all`。
- **等待与停止**。`wait_tasks` 支持 `mcp_N`。停止请求立即返回，发起 `tasks/cancel` 后保留轮询，直到与远端任务 ID 一致的 `tasks/get` 给出终态。收到取消回执仍为 `cancelling`，状态查询失败时为 `unknown`，持续持锁并退避重试。用户发起取消和实际终态分别报告。
- **Runtime 可见性**：运行中的 MCP 任务出现在 `Runtime::snapshot().tasks` 与任务摘要的 `runtime.tasks`、`/api/runtime/resources` 的 `tasks`（含各会话及子 Agent Runtime 中的运行项）；`POST /api/tasks/{id}/processes/{shell_id}/stop` 同时兼容 `mcp_N`（`stopProcess`）；桌面运行任务菜单列出 MCP 任务并提供停止按钮。

## 5. 资源调度与快速冲突反馈

`crates/workspace/src/scheduling.rs` 实现跨会话、跨子 Agent 共享的资源调度器。每个调用通过工具声明的 `Access` 申请资源：

| Access | 声明含义 | 与其他资源的关系 |
| --- | --- | --- |
| `Concurrent` | 不接触共享可变资源（如只读 Web、搜索、记忆读取） | 自由并发 |
| `WorkspaceRead` | 当前工作目录的只读访问（如只读 Bash 命令、只读工具） | 与其他只读及文件编辑并发；仍需等待独占工作区写 |
| `Workspace` | 当前工作目录的独占可能未知修改（如未知写命令） | 与同一工作目录的其他 `Workspace`/`WorkspaceRead` 互斥 |
| `File(key)` | 修改某个文件（`edit` / `write` 等） | 同一文件串行，不同文件并发；同时以只读声明关联工作区，跨 worktree 修改主检出文件时还会关联主工作区 |
| `Resource(key)` | 命名资源（如 `host:aliyun`、`service:web`、`ssh:<target>`、`chrome:tab:<id>`） | 同一命名资源串行 |
| `Startup` | 启动目录的共享资源（如 MCP 服务器、启动期安装/配置） | 与启动目录的独占工作区操作互斥 |

调度规则：

- **原子多资源申请**：一次文件修改会同时申请文件键和相关工作区只读声明；等待者不会持有部分资源，取消时也不会留下半套声明。
- **公平排队**：只在冲突请求之间按 FIFO 排队；排队中的写者阻止后续冲突请求插队以避免饥饿，但无关资源可以越过排队请求继续执行。
- **取消即撤销**：等待者被取消（Steer 撤销、Stop、超时）时其队列票直接删除并唤醒其他等待者；不存在轮询或空闲定时器。
- **快速冲突反馈**：当等待者被**后台持有者**挡住时，约 **1 秒**（`BACKGROUND_PATIENCE`）后返回明确错误，包含资源名、占用者（工具与调用编号）和后台 `shell_id`，并建议做独立工作、用 `wait_tasks` 等结果或用 `kill_shell` 停止（或把常驻服务改为带独立 `resource` 的 `service`）。不再沉默等待 60 秒或等待命令自然结束。
- **非后台冲突**：由前台调用短暂持有时继续等待；一旦该调用转入后台，等待者会在宽限期后收到上述冲突反馈。
- **Worktree 即独立工作区**：每个工作目录是自己的工作区；worktree 中的子 Agent 与主 Agent、其他 worktree 并行执行命令和修改文件，只有修改主检出文件或调用可能改动状态的 MCP 工具（`Startup`）时才需要等待。worktree 共享仓库 `.git`，多个 worktree 同时运行 git 命令仍可能遇到 git 锁文件。
- 调度器只协调 harness 内的工具，不控制外部程序或未声明的远程资源；未知写命令仍按整个工作区独占处理。

## 6. Runtime 快照、API 与 SDK

### 6.1 Runtime 快照

任务摘要包含 `runtime` 字段（`Runtime::snapshot()` 返回 `{calls, processes, tasks}`；Web 任务摘要在其基础上加 `agents`）：

```json
{
  "calls": [
    {
      "id": 7,
      "call_id": "toolu_...",
      "tool": "bash",
      "parent": null,
      "session": "s_...",
      "task": 3,
      "phase": "resource",
      "reason": "waiting for resource workspace",
      "elapsed_ms": 420,
      "resource": "the workspace",
      "owner": "bash #5",
      "holder": { "session": "s_...", "task": 2, "agent": null, "agent_type": null },
      "background": "shell_2",
      "queued": false
    },
    {
      "id": 8,
      "call_id": "toolu_...",
      "tool": "wait_tasks",
      "parent": null,
      "phase": "waiting",
      "elapsed_ms": 1200,
      "tasks": ["shell_2", "mcp_1"]
    }
  ],
  "processes": [
    { "id": "shell_2", "command": "cargo build", "service": false, "elapsed_ms": 12345, "session": "s_...", "task": 3 }
  ],
  "tasks": [
    { "id": "mcp_1", "server": "docs", "tool": "build", "status": "running", "elapsed_ms": 2345, "session": "s_...", "task": 3 }
  ],
  "agents": [
    { "id": "explore-1", "agent_type": "explore", "status": "running", "runtime": { "calls": [], "processes": [], "tasks": [] }, "wait": null }
  ]
}
```

- `phase` 取值：`preparing`、`permission`、`resource`（带 `resource`、`owner`、`holder`、`background`、`queued`）、`running`、`finishing`、`capacity`、`waiting`（带 `tasks`）、`post_hook`；调用还带 `reason` 人类可读原因与 `elapsed_ms`。
- 身份：`Runtime::Identity { session, task, agent, agent_type }` 随会话任务与子 Agent 设置，展平到 calls / processes / tasks / 资源持有者与等待原因中；子 Agent 的 `task` 是父任务数字 ID。
- 等待原因：`Runtime::wait()` 按 `Phase::wait_priority()` 返回优先级最高的等待原因，同优先级取最早调用（展平的 `{call, tool, phase, reason, resource, owner, background, queued, tasks, actor, holder}`）；优先级为 `resource` / `permission` / `waiting` / `capacity` 最高（0），其次 `finishing`（1）、`post_hook`（2）、`preparing`（3），`running` 最低。
- 任务摘要另有 `queued`：`[{id, delivery, text, attachments}]`。`agents` 只列运行中或仍有活动工作的子 Agent，并携带各自的完整 `runtime` 快照与 `wait`。

桌面端 `apps/web/src/runtime.ts` 将这些阶段映射为等待原因（如“等待权限确认”“等待工作区 · bash #5 · shell_2 占用中”“后台已满，等待空位”“收到追加指令，等待当前操作安全结束”“等待执行后钩子”），并用于会话、子 Agent 卡片（含父快照中的 `agents`）与运行任务菜单。

### 6.2 HTTP API

| 端点 | 说明 |
| --- | --- |
| `POST /api/tasks/{id}/messages` `{prompt, images?, delivery?}` | 发送消息；`delivery` 为 `steer`（默认，尽快到边界）或 `queue`（自然边界） |
| `POST /api/tasks/{id}/messages/{message}/withdraw` | 撤回模型尚未读取的消息，返回 `{text, images, task}`；已读取则失败 |
| `POST /api/tasks/{id}/processes/{shell_id}/stop` | 停止指定后台命令（`shell_N`）或 MCP 长任务（`mcp_N`），返回更新后的任务摘要；用户停止会唤醒模型（`wake = true`） |
| `GET /api/runtime/resources` | 跨会话资源调度视图 `{entries, tasks}`：`entries` 为持有/排队中的资源声明（`id`、`resources`、`owner`、`session`、`task`、`agent`、`agent_type`、`background`、`running`），`tasks` 汇总所有活动会话及子 Agent 中运行中的 MCP 长任务 |
| `POST /api/tasks/{id}/cancel` | 停止当前轮次（前台进程组终止、历史修复；后台进程保留） |
| `GET /api/tasks`、`GET /api/tasks/{id}` | 任务摘要包含 `runtime`（`calls`、`processes`、`tasks`、`agents`）、`wait` 与 `queued`；子 Agent 列表与详情也带 `runtime` |
| `GET /api/tasks/{id}/events` | SSE 事件流；除既有事件外还有 `queue`（未读消息数）、`waiting`（等待用户输入）、`waiting_tasks`（`wait_tasks` 正在等待的任务 ID）、`request_progress` 等；`runtime` 事件实时推送 `{runtime, wait}` 快照（仅实时、不写入回放日志，比较时去掉 elapsed 去重）；`status` 事件带 `{status, model, active, started, elapsed, wait, runtime}`，在等待原因或活动状态变化时立即推送 |

### 6.3 SDK

`packages/sdk/src/client.ts` 暴露：

- 类型：`Delivery = "queue" | "steer"`、`RuntimeIdentity`、`RuntimeCall`、`RuntimeWait`、`RuntimeProcess`、`RuntimeMcpTask`、`RuntimeAgent`、`RuntimeSnapshot`（含 `tasks` 与 `agents`）、`RuntimeResource`、`RuntimeResources`、`Task.runtime`、`Task.wait`、`Task.queued`；
- 方法：`api.send(id, prompt, images, delivery)`（默认 `steer`）、`api.withdraw(id, message)`、`api.stopProcess(id, process)`（接受 `shell_N` 或 `mcp_N`）、`api.resources()`（`GET /api/runtime/resources`）、`api.cancel(id)`、`api.stopSubagent(id, agent)`；
- `TaskEvent` 新增 `runtime`、`status` 事件（带 `wait` / `runtime` 快照）；子 Agent 列表与详情同样带 `runtime` 快照，可用于展示等待原因。

<a id="runtime-v1"></a>
### 6.4 任务协议 v1

[事件 JSON Schema](runtime-protocol.schema.json) 与 [SDK 类型](../packages/sdk/src/runtime.ts) 描述运行事件。主会话和子代理共享事件序号、终态记录和指标。每个执行器保留自己作用域内的短句柄、配额与 I/O。工具结果继续由原有的模型历史保存。

| 消费者 | 兼容行为 | v1 行为 |
| --- | --- | --- |
| 任务摘要及对话 SSE | 数字 `id`，原有 `calls/processes/tasks/agents`，实时 `runtime/status` | `runtime_task` 关联稳定 ID，历史游标独立 |
| 资源视图 | 命令和文件互斥关系保持原语义 | 调度器记录请求方和占用方任务 ID。事件只记录资源类别和占用任务 ID |
| SDK 和桌面 | 继续识别 `shell_N`、`mcp_N` 和子代理名 | 从快照接续事件，按稳定 ID 取消，轨迹面板展示耗时 |
| CLI | `/tasks`、`/stop` 和 `!command` | 列出并停止 MCP 任务，等待完成报告，支持按稳定 ID 取消 |

在 `/api/tasks/{id}/runtime` 下，`GET` 返回当前快照和游标。任务 ID 为 `t_` 加 32 位随机十六进制数。父子边使用 `parent`，模型调用使用 `call_id`，前后台交接保留原始 ID。快照含全部活动任务和最近 256 条终态。

- `GET /events?after=N` 返回序号大于 N 的事件并持续订阅。首条序号为 1，`Last-Event-ID` 优先。窗口保留 2048 条，游标过期或超前时 `runtime.reset` 带完整快照，客户端替换当前视图后从其序号继续。未知附加字段可忽略。
- `POST /wait` 接受 1 到 64 个不同的 `task_ids`、`mode`（`all` 或 `any`）以及 `timeout_ms`（默认 30000，最多 600000）。返回状态和 `completed` 或 `timeout`。等待不消费原工具输出。
- `POST /{task_id}/cancel` 幂等，客户端不能覆盖工具的取消策略。已开始的写入可能最终成功。脚本取消只传播给该脚本的前台调用。等待任务取消不会停止等待目标。
- `GET /metrics` 各耗时以毫秒为单位记录次数、总和、最大值与最近值。排队从登记到准入，执行从首次准入到交接或后置钩子，整体时间到终态。追加延迟从未撤回的 Steer 到下次请求、首段文本或无文本回复结束。指标只记录聚合数值和类别。

### 6.5 持久化与重启

Web 与桌面服务共用 SQLite TaskStore。每个会话持有独占文件锁，同一台机器上的第二个服务会跳过已打开的会话。单写入线程在事务内保存事件、最新状态、必要的进程记录和指标，按快照和事件窗口裁剪。启动、启动命令的放行点及需要持久确认的接口等待写入成功。内存中的等待者单独持有完成凭据，终态滚出窗口不影响已开始的等待。

工具执行前保存配对完整的历史检查点，运行中的模型历史保持不变。每个调用结束后按会话、子代理、消息位置和调用 ID 保存实际结果。加载时只替换对应的占位结果，整轮保存成功后清空暂存。进程在副作用和结果落盘之间退出时仍须人工核对。对话和命令输出不写入事件流。

服务启动时，RecoveryManager 先读取未完成的会话，再接收新任务。

- 独立监护进程在身份与资源记录提交后放行本地 Bash，保留原沙箱、工作目录、进程组和超时。监护进程持有私有目录的文件锁，服务校验身份指纹和退出凭据。通过校验的进程恢复排他资源，即便会话尚未重新打开。正常关闭会停止本地命令。
- `POST /recover` 接受 `{task_id, action}`。对 `adoptable` 命令执行 `adopt` 可接入会话的后台输出和完成通知。等待接管时也可以单独取消。对已结束的恢复记录执行 `acknowledge` 可清除提醒。接管和核对都不会再次运行命令。
- 身份验证失败标为 `identity_unverified`，不会根据旧 PID 发送信号。未决权限和提问标为 `dropped`，SSH 与 MCP 远端执行标为 `remote_unknown`，其他未完成调用标为 `review`。中断记录不会自动重试。
- `GET /{task_id}/output` 在当前会话内按需读取私有日志。日志位于 `~/.harness/runtime-processes`，单个命令最多 64 MiB，启动时清理超过 7 天且已释放锁的日志。单次最多返回 30000 字节及偏移量，超出保留范围的输出无法恢复。请按会话历史的敏感程度保护此目录。

## 7. 后台容量与已知限制

### 7.1 容量

- 每个会话保留 8 个后台命令和 8 个子 Agent 的独立配额。脚本最多同时驱动 16 个嵌套工具，未等待的调用也受限。QuickJS 线程与调度器之间最多暂存 32 个请求。
- 前台命令交接为后台时若后台槽已满，进入 `capacity` 阶段等待空位并重新申请；直接启动后台命令或子 Agent 在已满时被拒绝，需先停止一个或等待结束。
- 后台命令输出每命令最多保留 1 MB，`bash_output` 每次返回最新 30000 字节；已结束命令保留最近 16 条。
- 重新打开会话时，已验证的本地命令计入后台配额。

### 7.2 已知限制

1. 未知写命令仍可能持有整个工作区并与后续编辑冲突；现已从长时间等待改为约 1 秒内明确反馈，彻底解决需要更细粒度的资源声明或自动工作树隔离（P2）。
2. 已经开始的外部写操作（有副作用的 MCP、SSH 远端命令等）仍可能需要等待其完成；强制中断无法保证外部服务无副作用。SSH 超时或取消只关闭本地客户端，远端自行脱离连接的进程可能继续运行。
3. 后台进程达到 8 槽上限时仍需等待空位或手动停止占用进程。
4. 模型请求仍保持单会话串行，以保证上下文、工具结果和消息顺序正确。
5. 同一轮次仍需形成完整工具结果集合；工具可提前返回 `shell_id` 或中断结果，但尚未把所有工具转为完全独立的持久化任务。
6. worktree 共享 `.git`，多个 worktree 同时运行 git 命令可能遇到锁文件；未开启沙箱时，直接打开绝对路径的程序仍可能写到工作区外。
7. 重启不恢复等待队列、审批或脚本执行栈。远端写入的实际状态需要向目标系统核实。命令行独立会话没有 Web 服务的进程接管入口。
8. 同批次中后续文件写入可能需要等待前面脚本结束，即使脚本最终没有写入该文件。
9. MCP 取消是协作式的。远端长期不可用时，已托管任务会保留资源并显示未知状态。普通请求断开且没有服务器任务 ID 时无法查询实际副作用，请核实后再决定是否重试。

### 7.3 调度重构验收基线

2026-12-28 在 macOS 上运行 Rust 工作区测试，136 项通过。设置 `HARNESS_TEST_CHROME` 和 `HARNESS_TEST_NATIVE_NOTIFICATIONS=1` 后，`pnpm test:desktop` 共 116 项通过，包含真实 Chrome 扩展、Electron 和系统通知。另补测了带延迟管道尾部的进程清理和硬停止时 MCP 写入交接。并发测试通过文件信号控制编译、测试和消息到达时间。

`HARNESS_TEST_LIVE_MODEL=1 node --test tests/runtime-model.test.mjs` 单独调用用户配置的 HTTPS 模型，可能计费。使用独立空项目和最小工具集，只放行测试约定的命令。一次 DeepSeek V4.1 Flash 样本中，Steer 到交接约 369 毫秒，到首段文本约 2094 毫秒，Bash 调用和结果各一次。该样本不能代表延迟分布。

加入运行协议、持久化与进程接管后，同一环境下 Rust 工作区 140 项、桌面套件 134 项通过，桌面无跳过。恢复用例涵盖双服务同时打开会话、工具配对、远端状态未知、身份不匹配、接管前的资源互斥、停止和离线超时。测试使用独立数据目录与模拟模型，真实模型数据仅来自前述单独调用。
