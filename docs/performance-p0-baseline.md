# Performance P0：性能基线与崩溃恢复测试矩阵

本阶段（P0）只新增测量工具、测试和基线记录，**没有修改生产逻辑、数据库结构或 SQLite `synchronous` / WAL / checkpoint 配置**。后续 P1/P2 以及 Runtime / 子代理持久化优化都应以本文的固定负载和测试矩阵作为回归依据。

## 0. 交付物与运行方式

| 交付物 | 路径 | 用途 |
|---|---|---|
| 性能基线工具 | `scripts/perf/baseline.mjs` | 在隔离的临时 `$HOME` / 工作区中回放固定本地负载，输出可对比的 JSON 基线记录 |
| 辅助模块 | `scripts/perf/workloads.mjs`、`scripts/perf/wal.mjs`、`scripts/perf/rusage.mjs`、`scripts/perf/macos_rusage.py`、`scripts/perf/stats.mjs` | 本地 SSE mock 负载、SQLite WAL 帧解析、macOS 进程计数器、中位数/P95/峰值统计 |
| 基线工具单元测试 | `tests/perf-baseline.test.mjs` | 验证 WAL 事务/页写入计数、统计口径、负载确定性 |
| 崩溃恢复故障注入矩阵 | `tests/crash-recovery-matrix.test.mjs` | 真实 SIGKILL 进程级故障注入，独立临时数据库 + 临时工作区 |
| 本次基线记录 | `docs/performance/baselines/20270102T013538Z.json` | 本次实测 5 次中位数 / P95 / 峰值和全部原始样本 |
| 本报告 | `docs/performance-p0-baseline.md` | 负载、实测值、复现步骤、噪声与局限、下阶段阈值建议 |

运行命令：

```bash
# 基线工具（默认 5 次；首次或 UI 变更后先 pnpm build:ui 更新 apps/*/dist）
node scripts/perf/baseline.mjs --scenario all --iterations 5 --label "p0-baseline"
# 只测后端磁盘/事务/子代理，或只测 Electron Renderer/GPU
node scripts/perf/baseline.mjs --scenario server-multiagent --iterations 5
node scripts/perf/baseline.mjs --scenario streaming-ui --iterations 5

# 基线工具自身单测
node --test tests/perf-baseline.test.mjs

# 崩溃恢复矩阵（默认每个关键故障点 20 次；磁盘满场景默认 5 次）
node --test tests/crash-recovery-matrix.test.mjs
# 快速验证（调试时使用）
HARNESS_RECOVERY_REPEATS=1 HARNESS_RECOVERY_DISK_REPEATS=1 node --test tests/crash-recovery-matrix.test.mjs
```

工具只访问 `127.0.0.1` 上的本地 Anthropic SSE mock 服务，不调用真实模型、不读取或修改用户 `~/.harness` 数据，也不会设置 `HARNESS_TEST_LIVE_MODEL`。基线记录默认写到 `docs/performance/baselines/<UTC 时间戳>.json`；`--out` 可指定任意对比文件路径。

## 1. 测试环境与样本核实

- 机器：macOS 27.3.0 / arm64，10 个逻辑 CPU，16 GiB 内存，Node.js v24.12.0。
- 二进制：`target/debug/harness`（mtime `2027-01-02T00:28:31.419Z`）。
- UI：测量前执行 `pnpm build:ui`（web dist `2027-01-02T01:33:09.001Z`，desktop dist `2027-01-02T01:33:09.757Z`）。
- 仓库状态：本阶段建立基线时分支 `codex/harness-refactor`，HEAD `dcf1eb3`，工作区含此前已有的大量未提交改动（记录中 `git.dirty=true`，229 个 dirty 条目）；本阶段新增文件未触碰这些既有改动。
- 方案提到的两个真实会话确实存在于本机 `~/.harness/data.db`：
  - `20270102-003914-5ba7`（“审查简化过时的README文档”）：86 条消息、6,171 条 trajectory 事件、6 个子代理；`subagents` 行合计约 8.9 MB、`subagent_messages` 约 5.3 MB。
  - `20270102-004305-b1e7`（“排查后台槽位并发设置”）：90 条消息、3,402 条 trajectory 事件、2 个子代理、147 次 tool_result、635 条 text 事件。
- 没有逐字回放这两个真实会话：它们的 trajectory 事件不是可直接重放的模型请求/响应序列（且包含真实工具输入输出）。工具改用**等价的合成负载**，只参考其规模特征（6 个子代理 + 大量工具轮次；长 Markdown 流式回复 + Streamdown 动画）。差异与局限见第 5 节。

## 2. 固定负载描述

### 2.1 `server-multiagent`（磁盘写入 / SQLite / 子代理快照）

- 隔离临时 `HOME` + 工作区 + 全新 `data.db`，spawn `target/debug/harness --desktop`。
- 父代理第 1 个响应并行调用 6 个 `agent`（`general-purpose`）子代理；每个子代理执行 16 轮，每轮 2 个工具调用：`write`（12,000 字节）和 `read`（16,000 字节共享文件），最后输出 14,000 字节报告；父代理在子代理返回后再执行 2 个工具调用（read/write）并流式输出 120 个文本片段。
- 本地 SSE mock 在每次子代理请求之间查询只读 SQLite，记录子代理快照行长度，用于估算快照累计处理量。
- 采样：启动后握手基线；`proc_pid_rusage` 进程累计/工作负载增量；10 ms 轮询解析 `data.db-wal` 的帧头（页写入 = 帧数，事务 = 带提交标记的帧），支持 WAL 重置/truncate。

### 2.2 `streaming-ui`（Renderer / GPU CPU、动画对象、DOM、布局）

- 隔离 `HOME` + Electron 应用（`apps/desktop`，独立 `--user-data-dir`）+ 本地 SSE mock；通过 UI 发送一条提示，触发一条确定性长 Markdown 回复（56 个 section，7,694 字符，混合标题/段落/列表/代码块/表格/引用；切成 92 个文本增量，每 35 ms 发一个）。
- 窗口：从点击发送到页面出现末尾标记 `PERF-END-MARKER` 为流式窗口；随后 500 ms settle，再 300 ms 后进入 3 s 空闲窗口。
- 采样：
  - Renderer / GPU / Browser 平均 CPU：`proc_pid_rusage` 的 CPU 时间增量 ÷ 窗口时长，换算为 **one-core %**（100% = 单核满载；多线程进程可超过 100%）。峰值：Electron 主进程内 `app.getAppMetrics()` 每 ~200 ms 采样 `cpu.percentCPUUsage`（按整机逻辑核归一化），乘以逻辑核数 10 换算到同一 one-core 口径。
  - Physical footprint / lifetime max：`proc_pid_rusage`（Renderer、GPU、Browser）；`workingSetSize` 来自 app metrics。
  - 页面动画：CDP `Animation` 域统计 `animationCreated/Started`；`document.getAnimations()`（限定 `.log` 回复容器）每 400 ms 采样 active / running；`[data-sd-animate]` 每 200 ms 采样。
  - DOM：`document.querySelectorAll("*").length` 每 200 ms 采样峰值与 settle 后值。
  - Layout / Recalculate Style / Script / Task：CDP `Performance.getMetrics` 的窗口前后差值（毫秒/次数）。

## 3. 实测基线（5 次迭代，中位数 / P95 / 峰值）

记录文件：`docs/performance/baselines/20270102T013538Z.json`（包含全部 5 次原始值）。

### 3.1 `server-multiagent`（单次负载 ≈ 1.19 s，5 次）

| 指标 | 中位数 | P95 | 峰值 | 单位 |
|---|---:|---:|---:|---|
| `wall_ms` | 1193.9 | 1204.4 | 1204.4 | ms |
| `total_disk_written_bytes`（进程累计，含启动） | 197,234,688 | 201,347,072 | 201,347,072 | bytes |
| `workload_disk_written_bytes`（握手后增量） | 196,902,912 | 201,015,296 | 201,015,296 | bytes |
| `workload_logical_written_bytes`（`ri_logical_writes`） | 185,432,184 | 188,946,320 | 188,946,320 | bytes |
| `sqlite_transactions`（WAL 提交帧） | 874 | 915 | 915 | 事务 |
| `sqlite_page_writes`（WAL 帧） | 18,380 | 18,727 | 18,727 | 页 |
| `sqlite_wal_logical_bytes` | 75,726,176 | 77,155,816 | 77,155,816 | bytes |
| `sqlite_wal_resets` | 18 | 18 | 18 | 次 |
| `subagent_snapshot_cumulative_bytes` | 42,257,232 | 42,257,232 | 42,257,232 | bytes |
| `subagent_snapshot_final_bytes` | 4,957,638 | 4,957,638 | 4,957,638 | bytes |
| `subagent_snapshot_ratio`（累计 / 最终） | 8.524 | 8.524 | 8.524 | 倍 |
| `server_cpu_percent_workload`（one-core %） | 379.608 | 395.787 | 395.787 | % |
| `server_phys_footprint_bytes` | 60,441,080 | 62,112,296 | 62,112,296 | bytes |
| `db_file_bytes` | 7,671,808 | 8,990,720 | 8,990,720 | bytes |
| `trajectory_bytes` | 1,219,041 | 1,225,712 | 1,225,712 | bytes |

说明：服务器 CPU 379.6% one-core = 整机 37.96%（10 核机器，6 个子代理并行）；子代理快照累计字节约为最终保存字节的 8.52 倍（合成负载的轮数决定该比值，实测每次完全一致）。

### 3.2 `streaming-ui`（92 个 delta，流式 ~3.39 s + 500 ms settle + 3 s 空闲，5 次）

| 指标 | 中位数 | P95 | 峰值 | 单位 |
|---|---:|---:|---:|---|
| `stream_wall_ms` | 3390.9 | 3399.7 | 3399.7 | ms |
| `renderer_cpu_percent_avg`（one-core %） | 69.629 | 70.431 | 70.431 | % |
| `renderer_cpu_percent_peak`（one-core %） | 107.408 | 111.710 | 111.710 | % |
| `gpu_cpu_percent_avg`（one-core %） | 25.604 | 25.688 | 25.688 | % |
| `gpu_cpu_percent_peak`（one-core %） | 35.912 | 37.364 | 37.364 | % |
| `browser_cpu_percent_avg`（one-core %） | 7.418 | 7.560 | 7.560 | % |
| `browser_cpu_percent_peak`（one-core %） | 40.904 | 42.065 | 42.065 | % |
| `renderer_cpu_seconds` | 2.3609 | 2.3830 | 2.3830 | s |
| `gpu_cpu_seconds` | 0.8689 | 0.8705 | 0.8705 | s |
| `renderer_phys_footprint_bytes` | 294,241,984 | 296,191,680 | 296,191,680 | bytes |
| `renderer_lifetime_max_footprint_bytes` | 294,422,208 | 296,650,432 | 296,650,432 | bytes |
| `gpu_phys_footprint_bytes` | 523,175,184 | 524,944,608 | 524,944,608 | bytes |
| `browser_phys_footprint_bytes` | 57,247,520 | 57,378,592 | 57,378,592 | bytes |
| `animations_created_cdp` | 3,018 | 3,019 | 3,019 | 对象 |
| `animations_started_cdp` | 2,995 | 3,003 | 3,003 | 对象 |
| `animated_spans_peak` | 2,923 | 2,923 | 2,923 | 节点 |
| `active_animations_peak`（`getAnimations` 峰值） | 2,980 | 2,980 | 2,980 | 对象 |
| `running_animations_peak`（其中 running） | 336 | 337 | 337 | 对象 |
| `active_animations_after_settle` | 0 | 0 | 0 | 对象 |
| `dom_nodes_peak` | 3,808 | 3,808 | 3,808 | 节点 |
| `dom_nodes_after_settle` | 927 | 927 | 927 | 节点 |
| `layout_ms` | 31.93 | 32.38 | 32.38 | ms |
| `recalc_style_ms` | 223.97 | 226.56 | 226.56 | ms |
| `script_ms` | 392.52 | 394.58 | 394.58 | ms |
| `task_ms` | 1,446.37 | 1,455.17 | 1,455.17 | ms |
| `layout_count` | 133 | 134 | 134 | 次 |
| `recalc_style_count` | 395 | 398 | 398 | 次 |
| `idle_renderer_cpu_percent_avg`（one-core %） | 0.881 | 0.934 | 0.934 | % |
| `idle_renderer_cpu_percent_peak`（one-core %） | 3.902 | 5.061 | 5.061 | % |
| `idle_gpu_cpu_percent_avg`（one-core %） | 1.465 | 1.483 | 1.483 | % |
| `idle_browser_cpu_percent_avg`（one-core %） | 1.105 | 1.202 | 1.202 | % |
| `idle_running_animations_start` / `idle_active_animations` | 0 | 0 | 0 | 对象 |

说明：

- 动画对象问题复现：流式期间峰值同时存在 **2,980** 个 `Animation` 对象（3,018 个创建事件），但同一时刻 running 峰值仅 **336 个**——大量已完成/未执行的 fill-mode 动画对象仍被 `document.getAnimations()` 持有。settle 后 Streamdown 清理流式节点，`active_animations_after_settle=0`、DOM 回落到 927。
- CPU 口径换算：整机归一化值 = one-core 值 ÷ 10。对应 Renderer 平均 6.96%、峰值 10.74%，GPU 平均 2.56%、峰值 3.59%，空闲 Renderer 平均 0.088%。方案里“Renderer CPU 18%～61% / 目标平均 <15%、峰值 <30%”未注明归一化口径；本报告以 **one-core 口径**记录，并同时保留换算关系，避免跨机器比较歧义。
- 本工具口径与方案里“约 1.82 GiB 累计进程写入”不可直接数值对比：那是另一份进程累计值；本表 197 MB 是固定受控负载（6 子代理 × 16 轮）下的进程累计写入，用于后续同负载回归。

## 4. 崩溃恢复故障注入矩阵

测试文件：`tests/crash-recovery-matrix.test.mjs`。每个用例：独立临时 `HOME` / 工作区 / SQLite 数据库；mock 模型脚本化；真实 `SIGKILL` 杀 `harness --desktop`；重启后 resume + 继续一类请求验证恢复边界。默认每个关键故障点重复 **20 次**（`HARNESS_RECOVERY_REPEATS` 可覆盖），并发工具数循环 **2/3/5**（`HARNESS_RECOVERY_PARALLEL`），磁盘满场景默认重复 5 次（`HARNESS_RECOVERY_DISK_REPEATS`）。同时保留并反复验证现有 `pending_tool_results` 机制。

最后一次完整运行：**所有矩阵用例全部通过**（13 个非磁盘场景 × 20 次 + 磁盘满 × 5 次 = 265 次故障注入，0 失败）。

| 方案要求的强制终止时机 | 对应测试（`tests/crash-recovery-matrix.test.mjs`） | 断言要点 | 结果 |
|---|---|---|---|
| 工具调用检查点提交前 | `crash before the tool checkpoint commits runs nothing` | 无 checkpoint 占位、`pending_tool_results` 为空、工具未执行、恢复后模型请求无伪造 tool_result | 20/20 通过 |
| 检查点提交后、工具执行前 | `crash after the tool checkpoint commits and before execution recovers the call and placeholder` | 重启后 session `interrupted`、审批丢弃、call 恢复为 `interrupted/dropped`、占位 `MISSING_RESULT` 配对、工具未执行 | 20/20 通过 |
| 工具执行过程中 | `a completed tool result survives a crash before the round save`、`crash after 2 of N parallel tools...` | 运行中工具被中断后恢复为占位/不确定错误；未完成工具不冒充成功 | 20/20 通过 |
| 工具执行完成、结果保存后 | `a completed tool result survives a crash before the round save` | `pending_tool_results` 中的已完成结果在恢复后成为模型看到的真实结果，副作用日志只出现一次 | 20/20 通过 |
| 并行工具完成 2/5 时 | `crash after 2 of N parallel tools restores exactly the completed ones`（并发 2/3/5 循环；5 时正好 2/5） | 已完成项真实结果、未完成项 `MISSING_RESULT`、一 call 一 result、无重复副作用 | 20/20 通过 |
| 临时结果合并过程中 | `temp result merge is atomic and loses or duplicates nothing` | 在 3 个 250KB 读取结果写入 pending / 合并的窗口附近 kill；断言 `pending_tool_results` 为 0 或全 3（无半提交），消息表同步；重启后 3 个真实结果完整且无重复；`PRAGMA quick_check=ok` | 20/20 通过 |
| 子代理消息增量写入时 | `subagent messages are consistent after a mid-run crash` | 子代理 checkpoint 保存后崩溃；`subagents` / `subagent_messages` 均可解析、消息配对合法、重启后 API 列出子代理、父代理继续且子代理副作用不重复 | 20/20 通过 |
| Transcript 回填过程中 | `transcript backfill stays ordered with one result per call` | 流式回填中 SIGKILL；trajectory 位置连续无空洞、事件均合法 JSON、恢复后 tool_call/tool_result 各恰好一次、无错位/重复 | 20/20 通过 |
| Runtime 批量提交过程中 | `runtime journal batch commit preserves a consistent event boundary` | 8 个并行命令产生 runtime 事件时 kill；事件 seq 严格递增无重复、`runtime_metrics.seq >= max`、恢复后无运行中残留、命令不重跑 | 20/20 通过 |
| Compact 过程中 | `compaction crash keeps committed context and archives recoverable` | 交替测试：摘要流式中被杀（不落半截摘要、旧上下文完整）与摘要已提交后被杀（摘要保留、工具结果配对合法、旧副作用不重复） | 20/20 通过 |
| 用户取消过程中 | `crash while cancelling leaves no running state and no re-execution` | cancel 请求与 SIGKILL 竞争；重启后 `runtime_tasks` 无 terminal=0、快照无进程/活跃任务、取消结果配对一次、副作用不重跑 | 20/20 通过 |
| 多个窗口同时保存时 | `concurrent sessions in two windows never contaminate each other` | 两个后端进程共享 DB/工作区并发运行；杀 A 时 B 继续，重启 A 并同步保存；两份 session 各自的 tool_result/消息/副作用文件互不混入，无跨会话 pending | 20/20 通过 |
| 数据库迁移过程中 | `opening an older database preserves old data through migration` | 旧版 schema / 部分迁移 schema / 启动后立即 SIGKILL 三种变体；重启后新列/新表齐全、旧 session 数据与消息完整、可继续对话、`quick_check=ok` | 20/20 通过 |
| 磁盘空间不足时 | `a full disk reports the save failure instead of faking success` | 3 MB APFS 临时卷写满后发请求：任务状态 `error`，事件包含 `Could not checkpoint tool calls ... database or disk is full` 与保存失败 hook；工具未执行、无伪造完成记录；释放空间后 DB 仍可读且 `quick_check=ok` | 5/5 通过 |
| （额外）有副作用工具恢复不重复执行 | `recovered side-effect tools are never executed twice` | 并行组合 `write`（写文件）、`bash mv`（重命名）、`bash` 追加、命令执行、后台进程启动 + 一个慢工具；崩溃恢复后 5 个已完成结果正确、每个副作用日志/文件恰好一次，慢工具占位且不重跑 | 20/20 通过 |

## 5. 噪声、局限与如实说明

1. **单机环境噪声**：基线和矩阵都在同一台 macOS arm64、10 逻辑核机器上运行；测量期间没有并发跑其他构建/测试，但系统后台进程、Electron/Chromium 自身基线、GPU 共享状态仍会带来 ±1–3% 的波动（同一 5 次运行的 P95 与中位数已列出）。建议验收时使用同一台机器、同一 `target/debug/harness` 与 `pnpm build:ui` 产物，至少 5 次取中位数/P95/峰值。
2. **CPU 口径**：`proc_pid_rusage` 在 Apple silicon 上返回的是 mach 绝对时钟 tick（本机 24 MHz），工具用 `mach_timebase_info` 换算为 ns；平均 CPU = CPU 时间 ÷ 窗口时长，**100% 表示占满一个逻辑核**，多线程进程（如 6 个并行子代理的服务端、Chromium Renderer）可 >100%。Electron `percentCPUUsage` 是整机归一化值，工具采样后 ×逻辑核数换算到同一口径。峰值是 ~200 ms 窗口的平均值，会平滑掉短于窗口的瞬时尖峰。
3. **测量本身的开销**：UI 场景内有页面侧 200 ms `querySelectorAll` 采样、400 ms `document.getAnimations()` 采样（已降低频率避免污染）、CDP Animation/Performance 事件订阅，以及主进程 200 ms `getAppMetrics` 采样。这些开销计入 Renderer/Browser CPU 和内存中；`browser_cpu_*` 还包含 Playwright/CDP 通信开销，因此浏览器主进程 CPU 仅作趋势参考。
4. **磁盘写入语义**：`total_disk_written_bytes` / `workload_disk_written_bytes` 来自 `proc_pid_rusage` 的 `ri_diskio_byteswritten`（进程视角逻辑字节，含启动阶段）；未采集系统级设备物理写入字节（`unmeasured` 中标记 `system_wide_physical_disk_bytes`）。SQLite 事务/页写入通过 10 ms 轮询解析 WAL 帧得到：事务 = 带提交标记的帧，页写入 = WAL 帧数（不含 checkpoint 写回主库的页）；若 WAL 在两次轮询之间被重置并截断，可能少计，`sqlite_wal_resets` 一并记录（本负载稳定为 18 次，帧数约 18k 与 1000 页自动 checkpoint 规律吻合）。
5. **子代理快照累计量是代理指标**：工具在每次子代理模型请求前读取该子代理 `subagent_messages` + `subagents` 行长度并累加，再加最终快照长度，作为 `save_subagent` 写入字节的近似；并非对 `save_subagent` 内部字节数的直接打点（未改生产代码）。该指标精确可重复（5 次都是 42,257,232 bytes，ratio 8.524），用于对比优化前后是否从“整段重写”变为“接近新增”。
6. **UI 交互与清理时机**：流式窗口从点击发送到末尾标记渲染完成；末尾标记后 500 ms 内完成 settle 采样，因此 `active_animations_after_settle=0` 表示 Streamdown 在流式结束后会清理节点，但流式期间（约 3.4 s）已创建 ~3,018 个动画对象、峰值同时持有 2,980 个对象，这是 P2 要解决的问题。空闲窗口是在 settle+300 ms 后测 3 s；没有模拟长历史列表、侧栏轮询或后台任务，不代表所有真实空闲窗口负载。
7. **未采集项**：第一版按用户优先级只保证磁盘写入、SQLite 事务/页写入、子代理快照量、Renderer/GPU CPU、动画对象与 DOM 可测；Chrome Performance Trace、JS CPU Profile、Paint 耗时、React 组件提交次数、系统级物理磁盘 I/O 在记录里显式列为 `unmeasured`，后续可在同一记录结构上追加。
8. **样本差异**：`20270102-003914-5ba7` / `20270102-004305-b1e7` 只核实了存在与规模，并据此设计合成负载；合成负载的子代理轮数、Markdown 结构/增量节奏与真实会话不完全相同（真实 b1e7 文本增量跨 3 轮约 635 个；本合成单轮 92 个 delta、7.7KB 文本、约 3,018 个动画对象，规模贴近但不等于方案的 2,490 个）。所有测量仍是输入固定、可重复的本地回放，不消耗 Provider 额度。
9. **基线记录里的 git 状态**：建立基线时仓库工作区有大量先前未提交改动（`git.dirty=true`，229 个 dirty 条目），这不是 P0 造成的；本阶段只新增了本文件、工具、测试和基线记录，未改生产文件。

## 6. 本次实际运行过的命令

```text
pnpm build:ui
node scripts/perf/baseline.mjs --scenario server-multiagent --iterations 1 --out /tmp/perf-test-server.json   # 调试
node scripts/perf/baseline.mjs --scenario streaming-ui --iterations 1 --idle-ms 1000 --out /tmp/perf-test-ui.json  # 调试
node scripts/perf/baseline.mjs --scenario all --iterations 5 --label "p0-baseline"
node scripts/perf/baseline.mjs --scenario server-multiagent --iterations 1 --out /tmp/perf-test-server2.json   # 参数校准
node scripts/perf/baseline.mjs --scenario streaming-ui --iterations 1 --idle-ms 1000 --out /tmp/perf-test-ui4.json  # 参数校准
node --test tests/perf-baseline.test.mjs
HARNESS_RECOVERY_REPEATS=1 HARNESS_RECOVERY_DISK_REPEATS=1 node --test tests/crash-recovery-matrix.test.mjs  # 调试
node --test --test-reporter=dot tests/crash-recovery-matrix.test.mjs  # 默认 20 次重复 / 磁盘 5 次，全通过
node --test --test-reporter=dot tests/runtime-recovery.test.mjs        # 相关已有测试，全通过
node --test tests/runtime-protocol.test.mjs                            # 相关已有测试，2 个既有 Code Mode 用例失败（tokio 栈溢出/SIGABRT，与本阶段无生产改动无关）
```

未运行 `pnpm test:desktop`、`cargo test --workspace` 或其他全量测试；未设置 `HARNESS_TEST_LIVE_MODEL`。

## 7. 给后续阶段的验收阈值建议

原则：每次用**同一脚本、同一负载、同一机器**至少跑 5 次迭代，对比中位数 / P95 / 峰值；新增基线记录 JSON 归档到 `docs/performance/baselines/`。除非某阶段明确改动对应子系统，否则其他指标不应明显回退（建议容差：中位数回退 ≤5%，峰值回退 ≤10%）。CPU 阈值按本工具 **one-core %**（100% = 单核）表述；括号内给出整机归一化参考（本机 10 核）。

### P1 自动滚动统一调度

| 指标 | P0 基线（中位数 / P95 / 峰值） | P1 建议验收阈值 |
|---|---|---|
| `renderer_cpu_percent_avg` | 69.63 / 70.43 / 70.43 | 中位数 ≤ 49%（至少降 30%），P95 ≤ 52% |
| `renderer_cpu_percent_peak` | 107.41 / 111.71 / 111.71 | P95 ≤ 85%（至少降 20%） |
| `layout_ms` | 31.93 / 32.38 / 32.38 | 中位数 ≤ 25 ms（降 ≥20%） |
| `recalc_style_ms` | 223.97 / 226.56 / 226.56 | 中位数 ≤ 170 ms（降 ≥25%） |
| `script_ms` | 392.52 / 394.58 / 394.58 | 中位数 ≤ 340 ms（降 ≥12%） |
| `dom_nodes_peak` | 3,808 | 不得高于基线 |
| `idle_renderer_cpu_percent_avg` | 0.881 / 0.934 | 中位数 ≤ 1.5%（保持方案“空闲 <2%”目标），峰值不高于 P0 的 2 倍 |
| `gpu_cpu_percent_avg` | 25.60 / 25.69 | 不高于基线 +10% |
| 服务端/磁盘/子代理指标 | 见 3.1 | 本阶段不应回退（中位数回退 ≤5%） |

### P2 Streamdown 动画生命周期

| 指标 | P0 基线 | P2 建议验收阈值 |
|---|---|---|
| `active_animations_peak`（同时持有的动画对象） | 2,980 | ≤ 500 个（降 ≥83%；基线 running 峰值仅 336，即“只保留正在执行的动画”应接近 running 峰值，允许 ≤1.5× running 峰值） |
| `animations_created_cdp` / `animations_started_cdp` | 3,018 / 2,995 | 若保留同样淡入效果，允许创建数不增加（≤基线）；若能在创建端复用/移除完成对象，目标 ≤ 1,500（降 ≥50%） |
| `running_animations_peak` | 336 | 不高于基线（视觉效果不退化时 ≤ 400） |
| `active_animations_after_settle` / `animated_spans_after_settle` | 0 / 0 | 必须保持 0 |
| `renderer_cpu_percent_avg` | 69.63 | P1+P2 合计后中位数 ≤ 45%（降 ≥35%）；P95 ≤ 49% |
| `renderer_cpu_percent_peak` | 107.41 | P1+P2 合计后 P95 ≤ 80%（降 ≥25%，本机整机归一化约 8%） |
| `recalc_style_ms` / `script_ms` | 223.97 / 392.52 | 不高于 P1 阈值；P2 单独不超过基线的 80% |
| `renderer_phys_footprint_bytes` | 294.2 MB | 不超过基线 +10%（方案要求“不增加长期内存占用”） |

### 后续持久化 / Runtime 优化（方案总目标对应到本受控基线）

| 方案目标 | 对应本工具指标 | P0 基线 | 建议验收目标 |
|---|---|---|---|
| 累计磁盘写入降低 70% 以上 | `total_disk_written_bytes` / `workload_disk_written_bytes`（server-multiagent） | 197.23 MB / 196.90 MB | 中位数 ≤ 59.2 MB（降低 ≥70%，同负载、同 5 次迭代） |
| Runtime 数据库事务减少 60% 以上 | `sqlite_transactions` | 874 | 中位数 ≤ 350 |
| SQLite 页面写入同步下降 | `sqlite_page_writes` | 18,380 | 中位数 ≤ 7,350（降低 ≥60%；至少不得高于基线） |
| 子代理快照累计数据处理量接近实际新增数据量 | `subagent_snapshot_ratio` / `subagent_snapshot_cumulative_bytes` | 8.524× / 42.26 MB | 比值 ≤ 2.0×（累计 ≤ ~9.9 MB）；最终数据量 4.96 MB 不增加 |
| 流式输出 Renderer CPU 平均 <15%、峰值 <30%（按方案口径；本机需先对齐 one-core/整机口径） | `renderer_cpu_percent_avg` / `peak` | 69.63% / 107.41%（one-core）；6.96% / 10.74%（整机归一化） | 若按 one-core：平均 ≤ 45%（P1+P2 阶段）、最终 ≤ 30%（整机归一化 ≤3%）；若按整机归一化：平均 ≤15%、峰值 ≤30%（本工具同时输出两种换算所需的 `platform.cpus` 与口径说明） |
| 空闲窗口 CPU 稳定低于 2% | `idle_renderer_cpu_percent_avg` / `idle_gpu_cpu_percent_avg` | 0.881% / 1.465%（one-core） | 保持 <2% one-core，且峰值不得高于 5%（one-core） |
| 内存不增加长期占用 | `renderer_phys_footprint_bytes` / `gpu_phys_footprint_bytes` | 294.2 MB / 523.2 MB | 长时间运行后不超过基线 +10%（并记录 `lifetime_max`） |

建议每次阶段验收至少运行：

```bash
pnpm build:ui   # 若改动 UI / Electron 源码
node scripts/perf/baseline.mjs --scenario all --iterations 5 --label "p1-..."
node --test tests/crash-recovery-matrix.test.mjs   # 关键故障点默认 20 次
```

并把生成的 `docs/performance/baselines/<timestamp>.json` 与 P0 基线文件对比；崩溃恢复矩阵必须保持 0 失败，尤其确认“已完成结果不丢、未完成结果不伪造成功、有副作用工具不重复执行”。

## 8. P8 汇总时的口径补充

P8 最终汇总见 `docs/performance-final.md`，最终基线与记录为 `docs/performance/baselines/20270102T054316Z.json`（`--scenario all --iterations 5 --label "p8-final"`）。对本文口径的补充与修正：

1. **子代理快照指标已拆分**：本文第 3.1 节的 `subagent_snapshot_final_bytes`（4,957,638）是 P0 时 `subagent_messages` + `subagents` 记录之和；P4/P5 后基线工具分别输出 `subagent_snapshot_*`（消息增量）、`subagent_record_*`（记录行）和 `subagent_total_snapshot_ratio`，并且 transcript 从 `subagents.body` 拆到 `subagent_transcript_items`，所以 P0 的 final 字节与现在的 `subagent_snapshot_final_bytes`（仅消息）不能直接比较。后续对比请使用 `subagent_snapshot_ratio`、`subagent_record_ratio`、`subagent_total_snapshot_ratio` 与对应累计写入字节。
2. **新增 `layout_ms_per_layout`**（`layout_ms / layout_count`）：渲染器变慢时帧合并会让 `layout_ms`/`layout_count` 同时下降，只看 `layout_ms` 会误判；P8 最终为 0.395 ms/次（layout_count 89），`layout_ms` 35.95 ms 仍高于本文第 7 节建议的 ≤25 ms，原因见 `docs/performance-final.md` 第 5 节。
3. **13.2 体验指标补测**（只增加测量，不改生产行为）：
   - `first_text_latency_ms`：mock 网关发出第一个正文 chunk → 页面 `.answer` 首次出现文字（rAF 检查，含 ≤16.7 ms 量化误差；P8 中位 9.5 ms / P95 23.5 ms）。它测量的是传输+渲染管线延迟，不是相对原版的“额外延迟”。
   - `visual_update_count` 与 `visual_update_interval_{median,p95,max}_ms`：每帧检查最后一个 `.answer` 的文本增长，记录视觉更新间隔（P8 中位 50.6 ms、间隔 P95 67.1 ms、最大 86.1 ms；受 `VISUAL_INTERVAL=48 ms` 与显示帧量化约束）。
   - `answer_sections_present` / `answer_marker_present`：settle 后核对 56 个确定性章节标记与 `PERF-END-MARKER`（P8 全部 56/56 且 marker 存在）。注意检查使用 `.answer` 的 `textContent` 而非 `innerText`：已结束回复的代码块/表格带 `content-visibility: auto`，屏幕外块不会出现在 `innerText` 里，但 DOM 内容完整。
4. **P0 报告第 6 节记录的已知失败在 P8 复现**：`tests/runtime-protocol.test.mjs` 的 2 个 Code Mode 用例（tokio 栈溢出 → SIGABRT）与 `tests/runtime.test.mjs` 的 “Code Mode stops a pure JS timer…”（同样 SIGABRT）仍失败，与本阶段存储/子代理/前端调度改动无关，未修复，详见 `docs/performance-final.md` 第 3.3 节。
