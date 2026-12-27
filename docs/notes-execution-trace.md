# 调查笔记：执行过程面板（活动/工具调用时间线）的历史与现状

> 只读调查记录，供 `20261226-130417-8167` 会话修复执行过程面板时参考。
> 仓库：`/Users/guang/claude-guang/harness`，分支 `codex/harness-refactor`，HEAD `0a03403`（2026-12-23）。
> 说明：当前工作区是进行中的重构，大量新增/删除尚未提交：旧实现 `src/web/tasks.rs`、`src/web/index.html` 仍只存在于 HEAD；新实现 `crates/server/src/web/tasks.rs`、`apps/web/src/transcript.ts`、`apps/web/src/ToolActivity.tsx`、`apps/web/src/Conversation.tsx`、`apps/web/src/main.tsx`、`packages/sdk/src/client.ts` 在工作树中（其中部分只以空 blob 出现在 index，`Conversation.tsx`/`ToolActivity.tsx` 未跟踪）。下文“原设计”指 HEAD，“现状”指工作树。

## 1. 原始设计（HEAD `src/web/*`）

### 1.1 事件产生、存储、发送

- 事件源：Agent/Observer 回调逐条转成 JSON `Value`，`Task::push` 追加到任务自有内存日志并广播（`git show HEAD:src/web/tasks.rs` 603-609）。日志是 `Mutex<Vec<Sequenced>>`，`Sequenced` 本质是 `(seq, Arc<str>)`；`seq = log.len()`，单调递增，进程内从 0 开始（`HEAD:src/web/tasks.rs:599-609`）。
- 广播：`broadcast::channel(1024)`（`HEAD:src/web/tasks.rs:391`），`push` 先写 log 再 `tx.send`（`HEAD:src/web/tasks.rs:603-609`）。`subscribe(from)` 在 log 锁内取 `log[from..]` 的 backlog 并订阅广播（`HEAD:src/web/tasks.rs:614-617`）。
- SSE：`GET /api/tasks/{id}/events` 读 `Last-Event-ID` 或 `?after=`，`from = last_seen + 1`，先 backlog 再 live（`HEAD:src/web/mod.rs:1099-1113`）；每个事件用 `seq` 作为 SSE `id`（`HEAD:src/web/mod.rs:1125-1129`）。0a03403 起支持 `X-Harness-Thinking` 头部过滤 thinking（`HEAD:src/web/mod.rs:1121-1124`）。广播 lag 时 stream 直接结束，依赖浏览器重连从 log 续传（`HEAD:src/web/mod.rs:1114-1117`）。
- 历史重放：`history_events(messages)` 从已保存的对话重建 `user / text / text_end / thinking(complete) / tool_call / tool_result`（`HEAD:src/web/tasks.rs:165-229`；0a03403 加入 thinking）。`task.replay(agent)` 先 `push({"type":"reset"})`，再推全部历史事件和 context（`HEAD:src/web/tasks.rs:422-428`）；resume/rewind 时调用（`HEAD:src/web/mod.rs` 的 `task.replay(&agent)`，`HEAD:src/web/tasks.rs` 的 `rewind`）。
- 0a03403 将 `Sequenced` 改成带 `thinking` 标志的结构体（`HEAD:src/web/tasks.rs:57-60`），`thinking` 事件也进入 log 和广播，只在 SSE 出口按客户端头过滤（`HEAD:src/web/mod.rs:1121-1124`）；`thinking` 增量原样进日志（`HEAD:src/web/tasks.rs:830-834`）。3e4c359 起还有节流的 `request_progress`（`HEAD:src/web/tasks.rs:793-828`）。

### 1.2 前端渲染与工具结果配对

- 旧 UI（`HEAD:src/web/index.html`）是命令式 DOM：`EventSource` 连 SSE（`HEAD:src/web/index.html:786-787`），`renderEvent` 用 `switch(ev.type)` 直接往 `transcript` 追加/修改节点（`HEAD:src/web/index.html:1036-1164`）。
- 工具调用：收到 `tool_call` 追加一个 `<details class="tool">` 卡片，并压入全局 `pending` 数组（`HEAD:src/web/index.html:1056-1068`）；收到 `tool_result` 在 `pending` 里找第一条匹配项：`ev.id ? x.id === ev.id : x.name === ev.name`，命中后 `splice` 移除（`HEAD:src/web/index.html:1124-1126`）。并行同名调用靠队列顺序配对（FIFO）。
- 失败/取消：`error`/`cancelled` 调 `abandonPending` 把仍在 `pending` 的卡片标成“未完成/已取消”（`HEAD:src/web/index.html:840-845,1149-1154`）。
- `reset`：`transcript.replaceChildren(); pending=[]; assistantEl=null; subagents=new Map(); asks=[]`（`HEAD:src/web/index.html:1113`）；README 对 `reset` 的定义是“回退之后之前内容不再显示”（`README.zh-CN.md:135`）。`reset` 之前不清理服务端日志；它只是日志里的普通事件，没有额外序号/代际信息。
- 当时的序号机制仅此而已：单一 `seq`、SSE `id`、`after`/`Last-Event-ID` 续传；没有快照版本号、没有裁剪、没有 `event_seq`、没有前后端 generation。

## 2. 历次改动（按时间/逻辑）

| 时间 | 提交 | 改了什么 | 副作用 / 遗留 |
| --- | --- | --- | --- |
| 09-25 | cced6d6、3f83653 | 初始 Web 任务日志/SSE；`tool_call` 先记待完成卡片，`tool_result` 按 `name` 配对；`error/cancelled` 放弃 pending（`3f83653:src/web/index.html:529-600`） | 从一开始配对就依赖顺序/名称；无取消后如何恢复的语义 |
| 10-11 | e0a1160 | Observer 增加 `on_tool_call_id`/`on_tool_result_id`，实时事件开始带模型 tool id（`crates/core/src/agent/mod.rs:132-141`，仍保留旧 `on_tool_call/on_tool_result` 默认降级） | 历史与实时是否带 id 取决调用路径；id 可为空串；旧事件无 id |
| 10-20 | d611bc3 | 持久化会话、resume/rewind；引入 `replay` + `reset` 事件和 `history_events` | `reset` 变成“清空并重建”的唯一状态同步手段；重放内容仅覆盖 messages 能还原的事件（无权限/问答/进度/hooks）；回退会丢事件 |
| 11-16 | 160cf32 | 每轮工具调用后 agent 自动保存（autosave），持续把 conversation 写盘 | 与前端事件流分离；保存边界与日志边界不相同 |
| 12-16 | 40f0bdd | git worktree；`WebObserver` 观测路径扩展到子代理/多工作树；子代理事件经 reporter `task.push` | 多生产者在同一 log 上并发 `push`，没有因果序号；子代理 `subagent_status` 会混进主时间线（当时 UI 仍渲染 subagent 卡片） |
| 12-17 | c97c62d | `summary()` 新增 `event_seq`、`pending_permissions`、`pending_questions`、`pending_*_ids`；`event_seq = log.len()`；`user`/`tool_result` 带 images/media（`HEAD:src/web/tasks.rs:495-534`）；0a03403 之前已有 53+5 行改动 | `event_seq` 是“下一个序号/计数”，后续 refactor 让它语义改变；前端用 `seq >= event_seq` 判断是否实时副作用 |
| 12-19 | 8321bb4、2b37fe2 | context 事件、`started/elapsed` 计时；任务结束后保留 elapsed；context 通过 summary 和 `context` 事件双通道 | 又一条“事件 vs summary”双来源 |
| 12-22 | 3e4c359 | Web 流增加节流 `request_progress`（waiting/receiving/thinking/tool_input/text，500ms 节流） | 进度事件直接 `task.push`，没有后续的 `round/step/at` 测量包装；高频进度会把 1024 条日志塞满 |
| 12-23 | 0a03403 | `Sequenced` 带 `thinking` 标志；`thinking` 增量进入日志（可被 SSE 头过滤）；`history_events` 重放 thinking(complete)；`request_progress` 保持私有参数 | thinking delta 进入日志但任意客户端默认不可见；重放 thinking 与实时 delta 的形状/完成时间不同 |
| 未提交 | 工作树重构 | 后端换成 `EventLog`：`MAX_LOG_EVENTS=1024/4MB` 裁剪 `retain_tail`、`align_tool_boundary`、`bound_snapshot`、`turn_prefix`、`reserve`、`TrajectoryBuffer`；`WebObserver::measure` 注入 `round/step/at/duration_ms`、`thinking_end`、`request`/metrics；`push_review`/`turn_changes`、`artifact.published`；前端换成 React reducer `transcript.ts`（`reset` 增加 generation、工具 `tools` 行聚合、`conversationRows` 折叠「执行过程」）、`ToolActivity.tsx`（相邻成功调用折叠）、`trajectoryModel.ts`（独立的轨迹合并模型） | 新老语义叠加，产生下面第 3 节冲突 |

## 3. 当前混乱的可能根因清单（重现行号均为工作树现状）

1. **两个序号空间：共享 log 的 `seq` vs 按观看者分配的 snapshot `seq`**
   - `EventLog::reserve(count)` 只推进 `next` 并把空位留给快照，不写入共享 `events`（`crates/server/src/web/tasks.rs:233-243`）；`try_subscribe` 对快照重编号 `start + offset`（`tasks.rs:1710-1737`），`history_snapshot` 用 `seq: 0` 占位（`tasks.rs:1676-1684`）。
   - 结果：同一事件对不同观看者序号不同；共享 log 中同序号区段为空；`summary().event_seq` 取 `next`（`tasks.rs:1526,1554`）会把保留位也算进去，前端 `seq >= task.event_seq` 的实时副作用判断（`apps/web/src/main.tsx:201,214`）对快照重放/实时事件都可能误判。
   - SDK 对 `reset` 专门绕过去重（`packages/sdk/src/client.ts:256-262`），reset 后游标 `last` 可能小于之前的实时游标，或被重排后的快照序号覆盖，续传窗口不可再靠序号唯一确定。

2. **`reset` 语义被复用为“回退/重载/登录快照/裁剪快照”，前端一律当成清空重画**
   - 后端多个来源都会产生 reset：`replay_events`（`tasks.rs:1371-1394`）、`replay()` 清空共享 log（`tasks.rs:1398-1415`，`clear()` 只改 `first` 不清 `next`，`tasks.rs:191-195`）、以及 `try_subscribe` 对任意落出保留区的 `from` 返回 `bound_snapshot(...)`（`tasks.rs:1676-1684,1715-1736`）。前端 `transcript.ts:90` 对每个 `reset` 无条件清空并 `generation+1`。
   - 后果：断线重连、裁剪后的只读观看者、回退、resume 全部无差别抹掉当前 transcript、展开状态和本地 `dispatch` 的斜杠命令行（`main.tsx:306,325`）；reset 后只收到裁剪过的历史（见第 3 点），用户看到的是截断会话。
   - 服务重启/重新 attach 后任务对象重建，seq 从 0 重新开始，旧游标无法续；`replay` 前无版本号协商。

3. **tail snapshot 裁剪与历史重放模型互相打架**
   - `EventLog::retain_tail` 按 1024 条/4MB 丢最旧（`tasks.rs:32-37,201-227`）；任务结束再裁到 128 条/512KB（`tasks.rs:38-41,2003-2014`）；`bound_snapshot` 在重置快照里再按同样限制裁（`tasks.rs:147-169`）；`TrajectoryBuffer` 另有 16MB 上限（`tasks.rs:45,302-313`）。四套裁剪阈值（实时 log、completed log、snapshot、trajectory）互不联动。
   - 裁剪只做 `align_tool_boundary` 避免孤立 `tool_result`，但会静默丢掉旧 user prompt/旧思考/旧工具调用；快照里没有“已截断/还有更早历史”的标记，前端也没有处理。`align_tool_boundary` 以 `(id, name)` 为键（`tasks.rs:79-109`），把空 id 与无 id 视为不同键（实时事件在 `on_tool_call_timed` 里固定写 `Some(id)`，`tasks.rs:2184-2194`；旧 `on_tool_call` 路径不写 id，`tasks.rs:2251-2268`）。
   - `turn_prefix` 是单个任务级槽位（`tasks.rs:172-188,1687-1693`）：回合开始时拍一个 history 快照前缀，`try_subscribe` 把前缀与 `log.events` 按 `seq > boundary` 拼接（`tasks.rs:1715-1721`），期间被裁掉的中段不会补回；`TurnPrefix` drop 才清空（`tasks.rs:277-284`）。`start_locked` 先 publish user opener/status（`tasks.rs:1842-1843`），异步任务里才 `begin_prefix`（`tasks.rs:1849`）；这段窗口内 `try_subscribe` 会走 `log.backlog` 直接返回不含历史的实时片段，造成“新连接缺前半段”。测试 `empty_log_reconnect_waits_for_history_without_waiting_for_turn_end`（`tasks.rs:2421-2438`）只覆盖了 log 被清空/为空的情况。
   - `replay_events` 重放的历史与实时生成的事件不是同构：历史一次性把 `tool_call` 与对应 `tool_result` 相邻吐出（`tasks.rs:633-649`），实时结果按并发完成顺序到达（`crates/core/src/agent/calls.rs:148-196` 的 `FuturesUnordered`）；历史无 `at/duration_ms`（`tasks.rs:489-510`），实时有（`tasks.rs:2184-2195`）；历史 `user` 的 `turn` 从 0 重新编号（`tasks.rs:585-605`），实时用 `next_prompt_turn()` 从整段 conversation 算（`tasks.rs:1744-1758,1839-1840`），截断/重放后同一 prompt 的 `turn` 可能指向错误 fork 位置（`Conversation.tsx:161-164`）。

4. **订阅共享日志、广播滞后与连接重建**
   - 广播容量 1024（`tasks.rs:954`）与日志 1024 条/4MB 同量级；`request_progress` 和 thinking delta 会灌满通道。SSE 读取 `rx.recv().await.ok()` 把 `Lagged` 当流结束（`crates/server/src/web/mod.rs:3144-3148`），客户端 1s 后重连（`packages/sdk/src/client.ts:268-270`）；只有 workspace SSE 对 `Lagged` 显式发 reset（`crates/server/src/web/workspace.rs:314-327`），task SSE 没有。重连若游标落入已裁剪范围就退回 reset 快照，于是把“丢一段”升级为“清空重画”。
   - `subscribe` 在 log 锁内取 backlog 再 `tx.subscribe()`（`tasks.rs:1695-1738`），单看这一步没有事件缝隙；但 `push` 在释放 log 锁后另取 trajectory 锁（`tasks.rs:1664-1674`），快照/持久化与实时顺序不是同一临界区。`summary` 按 meta→log 顺序（`tasks.rs:1521-1572`）与 `push` 只锁 log，和其它只锁 meta 的路径仍可能读到跨状态。
   - `thinking` 事件在 SSE 出口被过滤（不写 id）而其他事件带 id（`mod.rs:3149-3159`）；默认不带 `X-Harness-Thinking` 的客户端按收到的最后一个 id 续传，跳过的是服务端按 seq 连续的事件，带 thinking 的客户端和不带 thinking 的客户端对同一时刻的 `last` 游标不同，快照/续传边界更难推理。

5. **没有稳定、可排序的事件身份/顺序，排序依据前后不一致**
   - `seq` 是进程内追加序，重启/重建任务后复位；广播 lag、裁剪、快照重编号都会改变客户端看到的序号。事件 payload 里没有 `turn/step/round` 全局稳定字段：`measure()` 给部分事件补 `round`/`step`（且二者赋同一个 `self.round`，`tasks.rs:2122-2128`），`request_progress`/thinking/status/context/user 直接 `push`（`tasks.rs:2142-2156,2213-2218,1761-1771,2261-2268`），`on_tool_call`/`on_tool_result` 旧路径也不走 `measure`（`tasks.rs:2251-2259`）。子代理 reporter 直接把任意事件 `task.push`（`tasks.rs:908-920`）。
   - 时间戳只有秒级 `unix_now()`（`tasks.rs:50-55`），同一秒内多事件并列；`duration_ms` 只对 timed 回调存在（`tasks.rs:2190-2194`）。`trajectoryModel.ts` 用 `kindOf` 推断 kind 并用 user/request 事件隐式递增 turn/step（`apps/web/src/trajectoryModel.ts:164-175,261-277`），和 `transcript.ts` 的顺序模型、`conversationRows` 的 turn 边界（`apps/web/src/transcript.ts:24-68`）各自独立计算。
   - 重试路径：`StreamEvent::Retry` 只发 `retry` 事件（`crates/core/src/llm/mod.rs:482-500`，`crates/core/src/agent/mod.rs:2151-2156`），不会撤销已经流进日志的上一轮 `text`/`thinking` 增量；前端 `transcript.ts:177` 仅追加一条 note，旧的部分回答仍留在行里，下一次输出又追加，表现为重复/错乱。`on_request_start` 只重置字节和相位（`tasks.rs:2197-2202`），不产生截断事件。

6. **前后端两套工具配对模型，且都依赖 id/名称/顺序**
   - 前端 `transcript.ts`：`tool_call` 追加到最后一个 `tools` 行（`transcript.ts:137-141`）；`tool_result` 从最新行往前扫，按 `event.id !== undefined ? step.id === event.id : true` 加 `step.name === event.name` 找未完成项（`transcript.ts:142-158`）。没有 id 时只按名称，且跨行只命中最近一行；有 id 时空串 `""` 也会被当作有效 id 精确匹配；历史重放用 `Some(id)` 但 id 可能为 `""`；id 缺失/重放丢 id 时落到按名 FIFO，若并行同名调用的完成顺序与调用顺序不同就会配错结果。
   - `trajectoryModel.ts` 又实现了一套 `pairTools`：显式 id 用 `i:` 键、无 id 用 `name@turn`（`trajectoryModel.ts:204-241`），允许 result 在 call 前到达；和 `transcript.ts` 的“只在已有 tools 行里找”“只向前看最新行”不一致。两边对孤儿结果的显示也不同（`trajectoryModel.ts:322-335` 单独成行；`transcript.ts` 无匹配就直接忽略返回 state，`transcript.ts:157`）。
   - 后端裁剪配对用 `ToolKey { id, name }`（`tasks.rs:79-109`），同样把空串 id、缺失 id 当成不同键；`align_tool_boundary` 用 HashMap 计数，只有被丢弃的 call 导致保留 result 成孤儿时才后移，无法识别“同一批次中多个同名/空 id 调用”的真实配对。配对依赖前后端各自复算，没有服务端稳定的 `call_id` 视图。

7. **计数与状态来源不一致**
   - 执行过程标题计数：`Conversation.tsx:73-86` 的 `Trace` 统计当前 `Trace.rows` 中 `tools` 行的 `steps.length`（只算已合并进来的 call）；`ToolActivity.tsx:144-161` 只对**相邻**成功调用折叠，失败/未完成会打断分组；`conversationRows` 又把 `thinking/tools/前导 text/note` 重新归入 trace（`transcript.ts:24-68`），所以计数随事件到达顺序/分组变化。
   - 别处还有独立计数：`Task.summary().turns` 是 `meta.turns += 1` 每次 `start_locked` 计一次（`tasks.rs:1819`，包含 wake/compact/skill 等所有 Work），不是用户 prompt 数；`next_prompt_turn` 用 `user_prompt_count`（`tasks.rs:1744-1758`）；`trajectoryModel` 用 `turn/step` 字段或按 `user`/`request` 推断（`trajectoryModel.ts:261-277`）；子代理工具数来自 `Subagent.tool_calls`（`apps/web/src/SubagentTree.tsx:85`、`AgentPane.tsx:89`、`main.tsx:445`），和执行过程面板的 tools 行无关；`turn_changes` 的 turn 来自 checkpoint（`tasks.rs:1313-1314,1354-1358`），用户事件 turn 来自 `next_prompt_turn`，两者来源不同。
   - `Task.summary().event_seq` 与 SSE `id` 的“数量/下一个序号”含义混用；`main.tsx:198,201,214` 用它过滤实时副作用，轮询 `task` 更新有延迟，导致快照/重放事件可能被当作“新事件”触发预览/子代理刷新，或实时事件被跳过。

8. **同一逻辑事件有多条通道/多种表示**
   - context：summary JSON 里有 `context`（`tasks.rs:1571`），事件流又有 `context`（`tasks.rs:62-64,1650-1657`）；前端同时从 `event.context` 和 `setContext` 更新（`main.tsx:180-185`），reset 时 `setContext(undefined)`（`main.tsx:179-183`）可能让轮询的 summary 值短暂丢失。
   - `artifact.published` 在发布工具执行时先推事件（`crates/server/src/web/artifacts.rs:243-248`），重放时在 `history_events` 里按文本包含 id 重新插到结果前（`tasks.rs:641-646`），`push_review`/`turn_changes` 又在保存或结束时推（`tasks.rs:1363-1369,1313-1314`）；`conversationRows` 把所有 `artifact.published` 移到本 turn 尾部（`transcript.ts:44-64`），而实时到达位置是工具结果之前，位置不一致。
   - `subagent_status`：旧 UI 把它画进主 transcript 的子代理卡片（`HEAD:src/web/index.html:1071-1084`）；工作树 reporter 主动丢弃非 running 的 `subagent_status`（`tasks.rs:915-917`），而前端 `transcript.ts:180` 也直接忽略 `subagent_status`；子代理详情改为独立轮询面板（`AgentPane.tsx:62-100`）。两块区域各自展示、计数口径不同。
   - `thinking`：实时用 delta + 结束时的 `thinking_end`（`tasks.rs:2213-2218,2160-2170`）；历史重放只发 `thinking complete:true`（`tasks.rs:626-627`），没有 `thinking_end`；`Conversation.tsx:58-71` 对 `elapsed undefined` 显示“已思考”，实时/重放显示不同文案，且 `transcript.ts:91-107` 合并连续 delta/complete 的规则依赖到达顺序。
   - `finish()` 只在 `done/error/cancelled` 标记未完成步骤为 interrupted（`transcript.ts:71-77,136,164-165`）；reset 后既没有这些事件，也在重放里丢失 pending 状态，孤儿/中断步骤长期显示“未完成”。

9. **权限/问答/局部交互没有可重放表示**
   - `permission`/`user_question` 及其 `_answered` 只通过实时 `push` 进入日志（`tasks.rs:675-748`），`history_events`/`replay_events` 不重建它们；reset 后待确认卡片消失（旧 UI 也如此：`index.html:1113` 清空 `asks/ pending`）。`summary` 只给 `pending_permission_ids`/`pending_question_ids` 计数，没有完整 request 结构供前端重建；断线重连期间答案/拒绝事件可能丢失，只剩一个计数差。
   - `permission_answered`/`user_question_answered` 处理是从 `rows` 按 `id` 过滤（`transcript.ts:159-162`）；如果 reset 快照把同一个问题 id 重新发包且序号不同，或答案事件在快照前被发，前端状态与 `pending_*` 计数可能不一致。

10. **多个“当前视图”不同步**
    - 主对话 `transcript.ts` 的执行过程、`AgentPane.tsx` 子代理 transcript、`Trajectory.tsx`/`trajectoryModel.ts` 轨迹、`ToolActivity.tsx` 自己折叠的分组，各有一套事件归并/配对逻辑；同一份工具调用在不同视图里可能显示为 1 条或 N 条、顺序不同、配对对象不同（`transcript.ts:142-158` vs `trajectoryModel.ts:209-241` vs `AgentPane.tsx:19-41`）。
    - 后端 `TrajectoryBuffer` 与实时 `EventLog` 是两套裁剪与持久化（`tasks.rs:286-333`，`tasks.rs:175-275`），`replay()` 重放时用 `trajectory.paused` 暂停写入（`tasks.rs:1407-1414`）但 `flush_trajectory` 遇错回填的行为（`tasks.rs:1252-1269`）与回放期间的新事件交错时，轨迹与实时/重放视图可能不一致。

## 4. 一句话总结

原始设计是“单进程内 append-only `Vec` + seq 广播 + 前端按 `ev.id/name` 配对 `pending`”，`reset` 只在回退时出现；重构在同一个协议上叠加了滚动裁剪、多观看者快照重编号、turn 前缀缓冲、round/step 测量、两套前端归并模型和轨迹/子代理视图，但没有统一事件身份、快照完整性标记和 reset 语义，于是裁剪、重置、重放、配对、计数、排序各自为政，执行过程面板就会出现“刷新/重连后内容消失或重复、工具结果挂错调用、执行过程计数跳动、展开状态丢失、乱序/串轮”的现象。
