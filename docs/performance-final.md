# Harness 性能优化最终汇总（P0–P8）

- 汇总时间：2027-01-02（最终基线记录 UTC `2027-01-02T05:43:16Z`）
- 分支 / 基线：`codex/harness-refactor`，HEAD `2dec838`（工作区含此前未提交改动与 P4–P8 改动，`git.dirty=true`，262 个 dirty 条目）
- 机器：macOS 27.3.0 / arm64，10 个逻辑 CPU，16 GiB 内存，Node.js v24.12.0
- 最终基线记录：`docs/performance/baselines/20270102T054316Z.json`（`--scenario all --iterations 5 --label "p8-final"`）
- 二进制：`target/debug/harness`（mtime `2027-01-02T05:07:41Z`）；UI 构建：`pnpm build:ui`（web dist `05:41:51Z`，desktop dist `05:41:52Z`）
- 本阶段没有修改任何生产行为，只新增测量（`scripts/perf/baseline.mjs`）与文档。

## 0. 结论速览

| 方向 | 结果 |
|---|---|
| 后端磁盘 / SQLite / 子代理快照 / 服务端内存 | **全部达标**：磁盘写入降 77.36%、事务降 63.62%、页写入降 70.04%、子代理消息快照比 8.524×→1.029×（含记录总比 1.076×）、服务端内存 -19.68% |
| 流式 Renderer / GPU / 动画 / 内存 / Recacl Style | **达标**：Renderer 平均 69.63→33.80 one-core（整机归一化 6.96%→3.38%），峰值 P95 111.71→61.52 one-core（11.17%→6.15%）；GPU 25.60→10.76 one-core（2.56%→1.08%）；动画峰值 2,980→14；DOM 3,808→894；Renderer footprint 294→144 MB |
| `layout_ms` | **未达标**：35.95 ms（目标 ≤25 ms），原因已定位且不是功能回归，见 2.4 / 5 |
| `script_ms` | 中位数 338.98 ms 刚好 ≤340 ms；P95 357.72 ms 超出阈值 |
| 体验验收（方案 13.2） | 多数项有测试覆盖；「首字相对原版额外延迟」「视觉更新间隔 P95 ≤50 ms」「与原版等价」未完全测量或未达标，见第 4 节 |
| 崩溃恢复与一致性 | 崩溃矩阵 279/279 通过；子代理存储一致性 2/2；Runtime 恢复 8/8；边界 7/7 |
| 既有失败（非本次改动） | `runtime-protocol` 2 个 Code Mode 用例（tokio 栈溢出 / SIGABRT）、`runtime` 1 个 Code Mode timer 用例（SIGABRT），见 3.3 |

## 1. 口径说明

1. **CPU**：`renderer_cpu_percent_avg` / `gpu_cpu_percent_avg` / `server_cpu_percent_workload` 等来自 macOS `proc_pid_rusage` 的 CPU 时间 ÷ 统计窗口，**one-core %**（100% = 一个逻辑核满载，多线程进程可 >100%）。峰值来自 Electron `app.getAppMetrics().percentCPUUsage` 每 ~200 ms 采样后 ×逻辑核数（10），同样换算到 one-core。**整机归一化值 = one-core ÷ 10**。方案里的百分比（Renderer 18%～61%、目标平均 <15%/峰值 <30%、GPU <5%、空闲 <2%）未注明口径，本报告所有目标同时给出两种口径，并明确标注达标口径。
2. **磁盘写入**：`workload_disk_written_bytes` 为握手后 `ri_diskio_byteswritten` 增量；`total_disk_written_bytes` 含进程启动。SQLite 事务/页写入通过 10 ms 轮询 WAL 帧头统计（`sqlite_transactions` / `sqlite_page_writes`）。
3. **子代理快照**：`subagent_snapshot_ratio` = 观察窗口内消息写入量（新增/变更 item 字节）与最终消息字节之比；`subagent_record_ratio` 为 `subagents` 记录行写入量/最终记录；`subagent_total_snapshot_ratio` 为二者合计。P0 时的 `subagent_snapshot_final_bytes` 是 messages+record 合计（4,957,638），P4/P5 后拆分为 messages 与 record，且 transcript 单独入表，因此不能与 P0 的 final 字节直接逐字比较，应以 ratio 和累计写入量为准。
4. **内存**：`*_phys_footprint_bytes`（MiB = 字节 ÷ 1,048,576）；记录 `lifetime_max` 作为长期峰值参考。
5. **P8 新增测量**（只加测量，不改被测行为）：
   - `first_text_latency_ms`：mock 网关发出第一个正文 chunk 的时刻 → 页面里最后一个 `.answer` 首次出现文字的时刻（两端均用 `performance.timeOrigin + performance.now()` 取同一时钟，rAF 每帧检查，含最多 1 帧 ≈16.7 ms 量化误差）。
   - `visual_update_count` / `visual_update_interval_{median,p95,max}_ms`：rAF 每帧比较最后一个 `.answer` 的文本长度，记录每次增长的帧时刻；间隔被量化到显示帧（~16.7 ms）。
   - `answer_sections_present` / `answer_marker_present`：settle 后用 release 的 `textContent`（不是 `innerText`，因为已结束回复的代码块/表格带 `content-visibility: auto`，屏幕外内容不在 `innerText` 中）核对 56 个确定性章节标记与末尾 `PERF-END-MARKER`。
   - `layout_ms_per_layout`：`layout_ms / layout_count`，避免“渲染变慢合并帧导致 layout_ms 下降”的误判；本阶段各记录均已带上。

## 2. 总表与目标对照

### 2.1 各阶段改动

| 阶段 | 状态 | 改动摘要 |
|---|---|---|
| P0 | commit `452b868` | 性能基线工具（`scripts/perf/*`）、崩溃恢复故障注入矩阵（`tests/crash-recovery-matrix.test.mjs`）、`docs/performance-p0-baseline.md` |
| P1 | commit `28ec9c9` | `Conversation.tsx` 自动滚动合并为每帧一次调度（内容/容器增长一次检查、尊重用户上滚） |
| P2 | commit `7ec73a0` | `AnswerMarkdown.tsx`：Streamdown 淡入只作用于仍在到达的文本（`inkPlugin` / `FadeBlock`、`fadeMs=190`、`activeChars=340`），结束块保持静态 |
| P3 | commit `2dec838` | `crates/server/src/storage/runtime.rs`：runtime 持久化微批处理（`BATCH_WINDOW=5ms`、`BATCH_WRITES=128`、`BATCH_BYTES=256KB`、`FLUSH_WINDOW=5ms`） |
| P4 | 工作区 | 子代理消息逐条增量持久化：`subagent_message_items` / `subagent_message_state`（`SUBAGENT_ITEMS_VERSION=2`），core 端 `SavePlan` + generation |
| P5 | 工作区 | 子代理 transcript 与 record 分离：`subagent_transcript_items` / `subagent_transcript_state`，媒体单独表；读取旧快照/内联 transcript 时事务内迁移 |
| P6 | 工作区 | 前端历史轮次缓存（`turns.ts`）、流式事件队列（`streamQueue.ts`：相邻 delta 合并、边界事件立即），`main.tsx` 视觉刷新节流（`VISUAL_INTERVAL=48` + 24 ms 底定时器），`.answer.streaming` 关闭代码块 `content-visibility` |
| P7 后端 | 工作区 | 子代理保存走同一 runtime writer 微批（同轮多子代理共享事务）；事务外完成 JSON/媒体编码（`PreparedTranscript`、`PreparedEvent`）；`pending_tool_results` 合并改为 leader/follower 零延迟批（`record_result`）；事件日志清理/已完成任务裁剪按批执行；旧库备份在事务外一次性 `VACUUM INTO` |
| P7 前端 | 工作区 | `taskRuntime.ts` 小 store（runtime 快照/序号与 `["tasks"]` 查询解耦、内容比较保持引用）；`fetchTasks`/`settledTask` 稳定任务列表引用；轮询 1 s/3 s 且 `refetchIntervalInBackground:false`；`Navigation`/`Chat` handlers memo、组件 memo；后台无 runtime 工作时不再整窗重渲染 |
| P8 | 工作区 | 最终回归、补测 13.2 指标、本文档与基线 `20270102T054316Z.json`、P0 文档口径补充 |

### 2.2 `server-multiagent`（5 次迭代中位数）

| 指标 | P0 | P3 | P4 | P5 | P7 后端 | **P8 最终** | 目标 | 判定 |
|---|---:|---:|---:|---:|---:|---:|---|---|
| `wall_ms` | 1193.9 | 1105 | 1058 | 789.7 | 877.8 | **868.5** | — | -27.3% |
| `total_disk_written_bytes` | 197.23 MB | 184.81 | 159.16 | 47.14 | 45.37 | **44.98 MB** | 参考 | -77.20% |
| `workload_disk_written_bytes` | 196.90 MB | 184.48 | 158.79 | 46.74 | 44.97 | **44.58 MB** | ≤59.2 MB（降≥70%） | **达标 -77.36%** |
| `workload_logical_written_bytes` | 185.43 MB | 174.31 | 145.85 | 45.19 | 49.01 | **49.27 MB** | — | -73.43% |
| `sqlite_transactions` | 874 | 487 | 479 | 468 | 324 | **318** | ≤350（降≥60%） | **达标 -63.62%** |
| `sqlite_page_writes` | 18,380 | 15,418 | 13,719 | 6,150 | 5,576 | **5,507** | ≤7,350（降≥60%） | **达标 -70.04%** |
| `sqlite_wal_logical_bytes` | 75.73 MB | 63.52 | 56.52 | 25.34 | 22.97 | **22.69 MB** | — | -70.04% |
| `sqlite_wal_resets` | 18 | 15 | 13 | 6 | 5 | **5** | — | — |
| `subagent_snapshot_ratio` | 8.524× | 8.524 | 1.029 | 1.029 | 1.029 | **1.029×** | ≤2.0× | **达标** |
| `subagent_record_ratio` | — | — | 8.206 | 1.921 | 1.921 | **1.921×** | ≤2.0× | **达标** |
| `subagent_total_snapshot_ratio` | — | — | 6.232 | 1.076 | 1.076 | **1.076×** | ≤2.0× | **达标** |
| `subagent_snapshot_cumulative_bytes` | 42.26 MB | 42.26 | 1.45 | 1.45 | 1.45 | **1.45 MB** | 接近新增 | **-96.56%** |
| `subagent_snapshot_final_bytes`（消息） | 4.96 MB* | 4.96* | 1.41 | 1.41 | 1.41 | **1.41 MB** | 不增加 | 见口径 1.3 |
| `server_phys_footprint_bytes` | 60.44 MB | 58.97 | 57.92 | 46.69 | 49.38 | **48.55 MB** | 不增加长期内存 | **-19.68%** |
| `server_cpu_percent_workload`（one-core） | 379.608 | 411.931 | 401.993 | 400.256 | 357.14 | **361.015**（整机 36.10%） | — | — |

\* P0/P3 的 final 是 messages+record 合计；P4 起拆分。

### 2.3 `streaming-ui`（5 次迭代中位数；峰值指标为 P95/峰值）

| 指标 | P0 | P2 | P6（修后） | P7 前端 | **P8 最终** | 目标 | 判定 |
|---|---:|---:|---:|---:|---:|---|---|
| `renderer_cpu_percent_avg`（one-core） | 69.629 | 47.287 | 33.774 | 33.934 | **33.798** | ≤45%（最终 one-core 30%） | one-core ≤45% **达标**；≤30% 未达；整机归一化 3.38% <15% **达标** |
| `renderer_cpu_percent_peak` P95（one-core） | 111.710 | 72.189 | 62.191 | 63.153 | **61.516**（中位 57.958） | ≤80% P95（最终 one-core 30%） | one-core ≤80% **达标**；整机归一化 6.15% <30% **达标** |
| `gpu_cpu_percent_avg`（one-core） | 25.604 | 23.607 | 13.171 | 11.23 | **10.763**（整机 1.08%） | <5%（且 ≤基线+10%） | 整机归一化 **达标**；one-core 未达，但较基线 -58% |
| `layout_ms` | 31.93 | 35.87 | 37.68 | 35.98 | **35.95** | ≤25 ms | **未达标**（+12.6% vs P0） |
| `layout_count` | 133 | 135 | 98 | 91 | **89** | — | — |
| `layout_ms_per_layout` | — | — | — | 0.395 | **0.395 ms** | — | — |
| `recalc_style_ms` | 223.97 | 200.37 | 116.15 | 117.13 | **117.08** | ≤170 ms | **达标**（-47.7%） |
| `script_ms` | 392.52 | 337.75 | 328.31 | 334.35 | **338.98** | ≤340 ms | 中位数**达标**（P95 357.72 超阈值） |
| `task_ms` | 1,446.37 | — | — | — | **741.61** | — | -48.7% |
| `dom_nodes_peak` | 3,808 | 1,060 | 881 | 886 | **894** | ≤1,060 | **达标** |
| `active_animations_peak` | 2,980 | 217 | 14 | 11 | **14** | ≤500 | **达标**（-99.5%） |
| `animations_created_cdp` / `started_cdp` | 3,018 / 2,995 | — | — | — | **316 / 308** | ≤基线 | **达标** |
| `active_animations_after_settle` | 0 | 0 | 0 | 0 | **0** | 必须 0 | **达标** |
| `renderer_phys_footprint_bytes` | 294.24 MB | 202.08 | 142.08 | 143.59 | **144.05 MB** | 不超过基线 +10% | **达标**（-51.0%） |
| `gpu_phys_footprint_bytes` | 523.18 MB | — | — | — | **355.91 MB** | 不超过基线 +10% | **达标**（-32.0%） |
| `browser_phys_footprint_bytes` | 57.25 MB | — | — | — | **59.87 MB** | 不超过基线 +10% | **达标**（+4.6%） |
| `idle_renderer_cpu_percent_avg`（one-core） | 0.881 | 0.770 | 0.606 | 0.936 | **0.843**（整机 0.084%） | <2% | **达标** |
| `idle_renderer_cpu_percent_peak`（one-core） | 3.902（P95 5.061） | 4.32（5.049） | 2.732（3.778） | 4.469（5.884） | **3.867（P95 4.21）** | ≤2×基线（7.80 / P95 10.12） | **达标**（见下方说明） |
| `stream_wall_ms` | 3,390.9 | — | — | — | **3,372.2** | — | — |

说明：空闲峰值有 ±1–2% one-core 的采样噪声。P8 中位 3.867、P95 4.21 均低于 P0（3.902 / 5.061）；P7 的一次记录（4.469 / 5.884）仍然低于 2×P0（7.80 / 10.12），但 P1 曾出现 8.723 的单次峰值。当前口径下“≤2×基线”成立，但这是噪声较大的指标，不应单独用来触发回退。

### 2.4 逐项对照方案原始目标

| 方案目标（原文口径） | 对应指标与实测 | 判定 |
|---|---|---|
| 累计磁盘写入降低 70% 以上 | `workload_disk_written_bytes` 196.90 MB → 44.58 MB（-77.36%），`total_disk_written_bytes` 197.23 → 44.98 MB（-77.20%），目标 ≤59.2 MB | **达标** |
| Runtime 数据库事务数量减少 60% 以上 | `sqlite_transactions` 874 → 318（-63.62%，目标 ≤350） | **达标** |
| SQLite 页面写入同步下降 | `sqlite_page_writes` 18,380 → 5,507（-70.04%，目标 ≤7,350） | **达标** |
| 子代理快照累计数据处理量：最终数据量约 26 倍 → 接近实际新增数据量 | 受控负载下 `subagent_snapshot_ratio` 8.524× → **1.029×**；`subagent_record_ratio` 8.206× → **1.921×**；合计 **1.076×**；累计消息写入 42.26 MB → 1.45 MB（-96.56%）。方案里的 26 倍是真实会话规模，本工具是等价合成负载，比值不可直接跨口径比较，但“从整段重写变为接近只写新增”的变化已验证 | **达标**（口径差异已注明） |
| 流式输出 Renderer CPU 平均低于 15%、峰值低于 30% | 整机归一化：平均 **3.38%**、峰值 P95 **6.15%**（中位 5.80%）→ 达标；one-core：平均 **33.80%**、峰值 P95 **61.52%**（中位 57.96%）→ 相对 15%/30% **未达标**，但相对 P0（69.63%/111.71%）已降 51%/45%，且满足 P0 报告建议的 one-core 阈值（平均 ≤45%、P95 ≤80%） | **整机口径达标；one-core 口径未达 15%/30%**（方案未注明口径） |
| GPU CPU 平均低于 5% | 整机归一化 **1.08%** → 达标；one-core **10.76%** → 未达；相对 P0 25.60% 下降 58%（满足“不高于基线 +10%”） | **整机口径达标；one-core 未达** |
| 空闲窗口 CPU 稳定低于 2% | 空闲 Renderer 平均 **0.843% one-core = 0.084% 整机**；空闲 GPU 平均 1.38% one-core = 0.138% 整机（P0 1.465% / 0.1465%） | **达标**（两种口径均 <2%） |
| 整体约 574～693 MiB → 不增加长期内存占用 | 本工具可测四进程合计：Renderer+GPU+Browser+Server **891.8 MiB（P0）→ 580.2 MiB（P8）**（-35%）；Renderer 280.6→137.4 MiB（-51%），GPU 498.9→339.4 MiB（-32%），Browser 54.6→57.1 MiB（+4.6%，在 +10% 内），Server 57.6→46.3 MiB（-19.7%）。绝对值与方案 574～693 MiB 非同一测量口径，仅作趋势对比 | **达标**（不增加，实际下降） |
| `layout_ms` 目标 ≤25 ms（P0 报告阈值） | 31.93（P0）→ **35.95 ms**；`layout_ms_per_layout` 0.369–0.423 ms/次，`layout_count` 89–93。约 75/91 次 layout 来自 transcript 提交（92 chunks / 3.4 s，48 ms 视觉间隔 + 24 ms 底定时器约 57 次 flush，无法再降），其余是提交后 1–2 ms 的极小二次 layout 与非 transcript 布局。P2 之前 layout_ms 较低是因为渲染器丢帧（92 chunk 只落 66 次 layout），并非更优 | **未达标**（结构性指标冲突，不是回归；见第 5 节） |
| `recalc_style_ms` ≤170 ms（P0 阈值） | 223.97 → **117.08 ms**（-47.7%） | **达标** |
| `script_ms` ≤340 ms（P0 阈值） | 392.52 → **338.98 ms** 中位（P95 357.72） | 中位数**达标**，P95 超阈值 |
| `dom_nodes_peak` ≤1,060 | 3,808 → **894** | **达标** |
| `active_animations_peak` ≤500 | 2,980 → **14** | **达标** |
| Renderer footprint 不超过基线 +10% | 294.24 → **144.05 MB**（-51.0%） | **达标** |

## 3. 最终回归结果

### 3.1 实际运行命令与结果

| 命令 | 结果 |
|---|---|
| `node --test tests/crash-recovery-matrix.test.mjs` | **279/279 通过**，0 失败（含 13 个非磁盘故障点 ×20 次、磁盘满 ×5 次的重复注入） |
| `node --test tests/subagent-storage-consistency.test.mjs` | **2/2 通过**（旧快照↔增量 items 恢复后模型请求一致；旧内联 transcript 首次续写迁移后读取一致） |
| `node --test tests/runtime-recovery.test.mjs` | **8/8 通过** |
| `node --test tests/runtime-boundaries.test.mjs` | **7/7 通过** |
| `node --test tests/conversation-scroll.test.mjs tests/streamdown-animation.test.mjs` | **2/2 通过**（自动滚动/上滚/切会话；流式淡入与结束后静态） |
| `node --test tests/conversation-turns.test.mjs tests/stream-batching.test.mjs tests/fork-turn.test.mjs` | **10/10 通过**（轮次缓存 3、事件队列 3、分叉 4） |
| `node --test tests/streaming.test.mjs` | **10/10 通过**（含长流式、并行工具、Markdown、滚动、重放、文件评审） |
| `node --test tests/archived-sessions.test.mjs tests/runtime-desktop.test.mjs` | **7/7 通过**（含 1 个 suite） |
| `node --test tests/perf-baseline.test.mjs`（额外） | **3/3 通过** |
| `cargo test -p harness storage` | **36 passed, 0 failed**（29 filtered out） |
| `cargo test -p harness-core subagent::` | **12 passed, 0 failed**（158 filtered out） |
| `cargo test -p harness-core agent::tests` | **13 passed, 0 failed**（157 filtered out） |
| `pnpm build:ui` | **通过**（web `tsc --noEmit` + vite build；desktop `tsc`） |
| `pnpm --filter @harness/web exec tsc --noEmit` | **通过** |
| `cargo check -p harness -p harness-core` | **通过**；仅有既有 warning：`clean_session_title` 未使用（`crates/server/src/web/mod.rs:1887`），以及 `harness-core` 测试 `crates/core/src/tools/documents.rs:1712` 的 `unused mut` |

### 3.2 崩溃恢复与一致性重点结论

- `crash-recovery-matrix` 默认重复次数下 279 个用例全部通过：工具检查点前/后、执行中、结果保存后、并行完成 2/5、临时结果合并、子代理消息增量写入、transcript 回填、runtime 批量提交、compact、取消、多窗口并发保存、旧库迁移、磁盘满、副作用工具不重复执行。
- 存储一致性测试确认：旧格式 `subagent_messages` / 内联 transcript 与新的 `subagent_message_items` / `subagent_transcript_items` 在恢复后给模型的请求完全一致；首次续写会一次性迁移。
- `cargo test -p harness storage` 中新增/相关用例覆盖：批量事务、flush 屏障、增量 items 往返与媒体、旧库备份、降级导出、事件裁剪、任务裁剪、pending results 合并等。

### 3.3 已知既有失败（本次未修改）

未运行 `pnpm test:desktop` 全量、未运行 `cargo test --workspace`；没有 `git stash` / `checkout` / `reset`。以下失败在 P0 记录（`docs/performance-p0-baseline.md` 第 6 节）中已出现同类现象，且不在本次 P4–P8 优化改动路径内（Code Mode 引擎/测试未由本阶段修改），按既有失败记录：

1. `node --test tests/runtime-protocol.test.mjs`：**4 通过 / 2 失败**（6 个用例）
   - `nested Code Mode calls share a journal with their parent and cancel only the selected run`：服务端 `thread 'tokio-rt-worker' has overflowed its stack` → `fatal runtime error: stack overflow, aborting`，客户端 `TypeError: fetch failed`，cause `UND_ERR_SOCKET: other side closed`。
   - `a script that returns before its calls cannot bypass capacity when draining`：`AssertionError: server exited while waiting for drained`，`'SIGABRT' !== null`。
2. `node --test tests/runtime.test.mjs`：**11 通过 / 1 失败**（12 个用例，2 个 suite）
   - `Code Mode stops a pure JS timer before a follow-up side effect`：`thread 'tokio-rt-worker' has overflowed its stack` → `fatal runtime error: stack overflow, aborting`，`AssertionError: server exited while waiting for timer started`，`'SIGABRT' !== null`。

两者根因相同（Code Mode 线程栈溢出导致子进程 SIGABRT），与本阶段 P4–P8 的存储/子代理/前端调度改动无交集；按要求未修。

## 4. 方案 13.2 体验验收

| 指标 | 要求 | 状态 | 证据 / 说明 |
|---|---|---|---|
| 首字额外延迟 | P95 不比原版增加超过 16 ms | **未测量（相对原版）**；已补绝对口径 | 新增 `first_text_latency_ms`：5 次 `[6.5, 9.4, 9.5, 22.2, 23.5]`，中位 **9.5 ms**，P95/峰值 **23.5 ms**。该值 = mock 发出第 1 个正文 chunk → 页面 `.answer` 首次出现文字（含网络/SSE/前端调度，rAF 最多 1 帧量化 ≈16.7 ms）。`streamQueue.enqueue` 对一段文本的第一个 delta 返回 `"now"`（`tests/stream-batching.test.mjs`），批处理不延迟首字。没有保留优化前的前端构建做 A/B，所以“相对原版额外延迟 ≤16 ms”本身未测；从首字立即 flush 的代码路径看不会新增等待。 |
| 正常输出视觉更新间隔 | 常规负载 P95 不超过 50 ms | **已补测；本负载未达 ≤50 ms** | 新增 `visual_update_*`：每轮 `visual_update_count` 62–63，间隔中位 **50.6 ms**（50.2–50.8），**间隔 P95 = 67.1 ms**（各轮 66.0–67.5），最大间隔 83.3 ms（80.9–86.1）。原因：`VISUAL_INTERVAL=48 ms` 在 60 Hz 下量化为 3 帧 ≈50 ms 下限，P95 落在 4 帧 ≈66.7 ms；本负载每 35 ms 到达一个 delta。这是节流设计值本身的量化结果，不是回归；若要求严格 ≤50 ms，需要把 `VISUAL_INTERVAL` 降到 <33 ms（会增加 layout/commit 次数）。 |
| 长时间卡顿 | 不出现新增的明显停顿 | **部分覆盖（无 A/B）** | 单轮最大视觉更新间隔 80.9–86.1 ms；单次 layout 0.395 ms（P95 0.423）；`stream_wall_ms` 3,372 ms 与 92×35 ms=3,220 ms 的发送节奏一致，无 >100 ms 的更新空窗。没有专门的 long-task / 原版对比测量。 |
| 终态显示 | 不遗漏最后一批文字 | **已覆盖** | `answer_marker_present` 5/5 = 1（末尾 `PERF-END-MARKER` 出现在 settle 后的正文），`tests/streaming.test.mjs` 等待最后一句“全部完成。”/“已核对全部四个文件。”，`tests/conversation-scroll.test.mjs` 等待“结束。”，`runtime-desktop`/`archived-sessions` 等待终态。 |
| 文本完整性 | 100% 一致 | **已覆盖（章节/标记级 + 单测/集成）** | `answer_sections_present` 5/5 = **56/56**（56 个确定性章节标记全部出现在 `.answer` textContent 中），`answer_marker_present` 5/5；`conversation-turns.test.mjs` 断言轮次分组与平铺 transcript 行/交付卡片完全一致；`stream-batching.test.mjs` 断言合并只发生在相邻同类 delta、不改变顺序；`streaming.test.mjs`、`fork-turn.test.mjs` 断言最终文本、合理截断与重放。未做“渲染后 DOM 文本 vs 原始 Markdown 逐字符相等”（Markdown 渲染本来会改变标记），但正文内容无丢失。 |
| Markdown 最终结果 | 与原版等价 | **已覆盖（结构/渲染断言）；无 A/B 等价对比** | `tests/streamdown-animation.test.mjs` 断言 `strong`、inline-code、2 个列表项、2 个表格单元格、blockquote 在暂停与结束后的内容；`tests/streaming.test.mjs` 断言粗体、代码块、工具/thinking 折叠与重放；`AnswerMarkdown.tsx` 的块级解析/静态落定不改变 Markdown 语法输出。没有用优化前构建做逐 DOM/截图等价对比。 |
| 用户向上滚动 | 不被自动拉回 | **已覆盖** | `tests/conversation-scroll.test.mjs`：排队滚动 pass 到期前上滚，断言 `scrollTop=0`、出现“回到最新消息”、120 ms 后仍为 0；回到末边后恢复跟随；手动展开 trace/thinking 不改变阅读位置。 |
| 历史回答 | 不重新闪烁或执行渐入动画 | **已覆盖** | `tests/streamdown-animation.test.mjs`：已有块 `spans=0` 且后续文本到达时 `replayed=0`、结束/暂停时 `running animations=0`；`tests/conversation-turns.test.mjs`：已完成轮次的视图对象与 `items` 引用在另一轮流式期间保持不变；基线 settle 后 `active_animations_after_settle=0`、`animated_spans_after_settle=0`。 |
| 权限请求 | 不因文本批处理而延迟 | **已覆盖（逻辑/集成）** | `tests/stream-batching.test.mjs`：`permission` / `user_question` / `tool_call` / `text_end` / `cancelled` / `done` 等边界事件返回 `"now"` 并清空 delta 状态（会先把队列中的文本一起 flush）；`tests/streaming.test.mjs`：流式文本中途出现权限请求，`允许一次` 可见可点，随后继续流式与工具执行。未在基线负载里加入权限请求测实际延迟毫秒数。 |
| 切换会话 | 不串消息、不残留旧滚动操作 | **已覆盖** | `tests/conversation-scroll.test.mjs`：排队滚动 pass 后切到第二个会话，断言 `scrollTop=0` 且显示第二会话回复、再切回第一会话内容完整；`tests/conversation-turns.test.mjs`：流式只重分组自己的轮次、reset 生成新 key 不复用旧视图；`tests/runtime-desktop.test.mjs`/`archived-sessions.test.mjs` 覆盖会话切换与恢复流程。 |

未测量项与原因汇总：

- **首字相对原版的额外延迟**、**Markdown 与原版逐字/DOM 等价**、**长时间卡顿相对原版的增量**：需要优化前构建（P1 之前）做 A/B；按约束未回退/重建旧版。
- **权限请求的实际延迟毫秒数**：基线 `streaming-ui` 负载只包含文本流，不含权限请求；由事件队列单测与流式集成测试覆盖行为顺序。
- **React commit 次数、JS CPU Profile、Paint 耗时、系统级物理磁盘写入**：继承 P0 记录中的 `unmeasured`，本阶段未新增采集。
- **`layout_ms` ≤25 ms**：未能达标；属于指标与节流目标的冲突（见第 5 节），未通过牺牲 `VISUAL_INTERVAL`（会增加每帧布局次数并推高 Renderer CPU/layout_count）去“凑数”。

## 5. 未达标 / 需注意项

1. **`layout_ms` 35.95 ms vs 目标 ≤25 ms**：`layout_ms ≈ 提交次数 × 单次全文档 layout 成本`。P8 每轮 89–93 次 layout、单次 0.37–0.42 ms。约 75 次来自 transcript 的流式提交（92 chunks / 3.4 s，48 ms 视觉间隔 + 24 ms 底定时器，约 57 次 flush 已是下限），13 次是提交后 1–2 ms 的极小二次 layout（每次 0.07–0.2 ms），非 transcript 布局约 10 次。P2 之前 `layout_ms` 更低（31.93 ms）是因为渲染器丢帧：92 个 chunk 只触发 66 次 layout。要显著低于 25 ms 需要进一步减少提交次数或降低单次全文档布局成本（例如虚拟化长回复/避免全量文本重新布局），但提高 `VISUAL_INTERVAL` 会降低视觉流畅度；本阶段不改生产行为，保留现状并记录 `layout_ms_per_layout` 防止误判。
2. **视觉更新间隔 P95 67.1 ms** vs 13.2 的 ≤50 ms：同上，由 `VISUAL_INTERVAL=48 ms` 的帧量化决定（中位数 ≈50.6 ms 已贴近下限），不是功能回归。
3. **Renderer/GPU 的 15%/30%/5% 目标取决于口径**：整机归一化全部达标；one-core 口径下 Renderer 平均 33.8%、峰值 61.5%、GPU 10.8% 超过方案绝对数字，但相对 P0 分别下降 51%/45%/58%。方案原文未写明口径，P0 报告已说明这一点。
4. **`script_ms` P95 357.72 ms > 340 ms**：中位数 338.98 ms 在阈值内，但 5 次迭代中有 1 次超过 340；属于轻微边缘。
5. **`idle_renderer_cpu_percent_peak` 波动**：P8 3.867（P95 4.21）低于 P0 3.902（5.061），但该指标受采样时机和系统噪声影响大（历史单次曾到 8.723），建议后续用多次中位数判断。
6. **回归测试未发现功能回归**；所有本次相关测试均通过（已知既有 Code Mode 失败除外）。

## 6. 回退方式

| 优化 | 回退方式 | 影响 / 注意 |
|---|---|---|
| P1 自动滚动单帧调度 | revert commit `28ec9c9`（`apps/web/src/Conversation.tsx`） | 回退后仍尊重用户上滚，但每个内容/容器增长各排一次滚动 |
| P2 Streamdown 淡入生命周期 | revert commit `7ec73a0`（`apps/web/src/AnswerMarkdown.tsx`、`apps/web/src/Answer.tsx`）；或调大/调小 `fadeMs`（当前 190 ms）与 `activeChars`（当前 340）控制淡入保留窗口 | 回退后长回复会重新创建大量动画对象（P0 峰值 2,980）并提高 Renderer CPU |
| P3/P7 runtime 微批处理与事务准备 | `crates/server/src/storage/runtime.rs` 把 `BATCH_WINDOW` / `FLUSH_WINDOW` 设为 `Duration::ZERO`（每个写单独提交，恢复原同步提交行为；正确性测试仍适用）；完整回退 P3 可 revert `2dec838`，P7 的 `PreparedEvent` 准备逻辑可保留（只影响事务外编码） | `critical()` 写（进程记录、recovery、cancel）本来就不等待窗口；恢复语义不变 |
| P4/P5 子代理增量存储与 transcript 分离 | 不删表即可关闭：把 `crates/server/src/storage.rs:1224/1228` 的 `supports_subagent_incremental()` / `supports_subagent_transcript_items()` 改为 `false`，core 会回退为整段 `subagent_messages` / 内联 `transcript` 写法；旧数据不丢（读路径兼容）。已写入新表的数据可用 `Backend::export_legacy_subagent` 逐个子代理降级回旧格式（含媒体还原），或停服后恢复迁移前备份文件 | 关闭后写入量回到 P4 前水平（但磁盘/事务目标会失效）；备份见第 7 节 |
| P6 前端轮次缓存 / 流式调度 | `turns.ts` 的缓存可通过每次传入新的 `emptyTurnCache()` 停用（只影响性能不改变输出）；`streamQueue.ts` 的合并与 `main.tsx` 的 `VISUAL_INTERVAL`（48 ms，第 34 行）及 24 ms 底定时器（第 264 行附近）可调回即时 flush（需同时恢复 `enqueue`/调度处的 `"now"` 行为）；无运行时开关 | 回退会提高 Renderer CPU、layout_count 与动画/布局开销，不影响文本完整性；`VISUAL_INTERVAL` 增大则视觉更新更慢（会更偏离 13.2 的 ≤50 ms） |
| P7 前端 `taskRuntime` 小 store / 轮询 / memo | 回退相关工作区 hunk（`taskRuntime.ts`、`main.tsx`、`Conversation.tsx`、`Navigation.tsx` 等）；保留 `["tasks"]` 查询中 runtime 字段的旧写法 | 回退后轮询与 runtime 更新会重新触发整窗重渲染，空闲/前台 CPU 可能回升 |
| P8 测量 | 删除 `scripts/perf/baseline.mjs` 中的 `resetVisualProbe` / `readVisualProbe` / `answer_*` 指标即可，不影响生产 | 仅测量工具 |

## 7. 兼容与迁移

1. **新表（`crates/server/src/storage/media.sql`，随 `open()` 在同一事务内 `CREATE TABLE IF NOT EXISTS`）**：
   - `subagent_message_items`、`subagent_message_state`（P4，逐条消息 + 总条数/版本/代数）
   - `subagent_transcript_items`、`subagent_transcript_state`（P5，逐条 transcript）
   - `subagent_message_media`、`subagent_transcript_media`、`session_media`、`session_media_links`、`storage_meta`（媒体外置与迁移备份元数据）
   - 版本常量：`SUBAGENT_ITEMS_VERSION = 2`、`SUBAGENT_TRANSCRIPT_VERSION = 2`；SQLite `PRAGMA user_version` 仍保持 1，无需升库版本。
2. **旧库兼容**：`Storage::open` 对 `user_version <= 1` 的库做增量建表和 `ALTER TABLE`；旧 `subagent_messages` 行 / `subagents.body` 内联 transcript 保持可读。首次读取或续写旧子代理时在事务内 `migrate_legacy` / `migrate_legacy_transcript` 转为新表，并删除旧行（原子，崩溃可重试）。`cargo test -p harness storage` 的 `old_database_*` / `legacy_*_migrates_atomically_with_media_and_pending_results` 等用例覆盖。
3. **迁移前备份**：`backup_before_migration` 在第一次新格式保存改写任何旧子代理前，用 `VACUUM INTO` 生成一致副本 `data.db.pre-subagent-items-<unix>-<pid>.bak`，路径写入 `storage_meta.subagent_items_backup`，只做一次；备份在共享写事务之外执行，备份失败只让该次保存失败、不破坏原库。恢复方法：停掉所有 Harness 后端 → 删除 `data.db-wal`/`data.db-shm` → 用 `.bak` 覆盖 `data.db` → 用旧版本打开。
4. **降级导出**：`Backend::export_legacy_subagent(id, position)` 将指定子代理的 items/transcript 写回 `subagent_messages` 与 `subagents.body.transcript`，媒体还原为内联引用，并清除 `subagent_*_state` / `items` 行；`export_legacy_subagent_downgrades_new_items_and_migrates_back` 与 `export_legacy_subagent_puts_the_transcript_back_into_the_record` 验证了降级与再次升级。当前它是 `Backend` 能力接口，尚未暴露为独立 CLI 子命令。
5. **媒体清理**：`media_release` 触发器会同时检查 `session_media_links`、`subagent_message_media`、`subagent_transcript_media` 三个引用表，删除一个引用不会误删仍被其他表引用的媒体；`old_release_triggers_learn_about_every_media_table` 覆盖旧库触发器替换。
6. **Runtime journal 表**：`runtime.sql` 的 `runtime_tasks` / `runtime_task_events` / `runtime_metrics` / `runtime_processes` / `runtime_worktrees` / `pending_tool_results` 随 `open()` 补齐；P3/P7 只改批处理与事务范围，不改表结构语义。

## 8. 交付物与未提交文件建议

本阶段（P8）新增/修改：

- 修改 `scripts/perf/baseline.mjs`：新增 `first_text_latency_ms`、`visual_update_count`、`visual_update_interval_{median,p95,max}_ms`、`answer_sections_present`、`answer_marker_present` 指标与说明（只测量，不改生产行为；同时保留工作区已有的 `layout_ms_per_layout`、子代理 record/total ratio 等 P4–P7 改动）。
- 新增 `docs/performance/baselines/20270102T054316Z.json`（`p8-final`，5 次迭代，两个场景）。
- 新增本文档 `docs/performance-final.md`。
- 修改 `docs/performance-p0-baseline.md`：追加 P8 口径补充与新指标说明。
- 新增 `docs/performance/commit-plan.md`：最后统一 commit 使用的完整未提交文件清单与建议 commit 划分（含 P4–P8 性能文件与其余既有改动的主题分组）。
- 未创建任何 commit；未 stash / checkout / reset 任何文件；工作区原有改动全部保留。

性能优化（P4–P8）相关但尚未提交的工作区文件（P0–P3 已提交文件不在此列）：

- 后端 / core：`crates/core/src/session/mod.rs`、`crates/core/src/subagent/runtime.rs`、`crates/core/src/subagent/mod.rs`、`crates/server/src/storage.rs`、`crates/server/src/storage/runtime.rs`、`crates/server/src/storage/media.rs`（新）、`crates/server/src/storage/media.sql`（新）、`crates/server/src/web/tasks.rs`（仅其中与存储/事务/后台保留相关的 hunk；该文件还混有其它既有改动）
- 前端：`apps/web/src/main.tsx`、`apps/web/src/Conversation.tsx`、`apps/web/src/Answer.tsx`、`apps/web/src/AnswerMarkdown.tsx`、`apps/web/src/transcript.ts`、`apps/web/src/turns.ts`（新）、`apps/web/src/streamQueue.ts`（新）、`apps/web/src/taskRuntime.ts`（新）；以及 `apps/web/src/style.css` 中 `.answer.streaming` 的 `content-visibility` hunk（该文件另含其他样式改动）
- 测试：`tests/crash-recovery-matrix.test.mjs`（工作区新增/调整）、`tests/subagent-storage-consistency.test.mjs`（新）、`tests/conversation-turns.test.mjs`（新）、`tests/stream-batching.test.mjs`（新）
- 基线数据：`docs/performance/baselines/20270102T031823Z.json`、`034240Z`、`043122Z`、`043250Z`、`050319Z`、`050633Z`、`050658Z`、`050920Z`、`053716Z`、`054316Z`（新）、`p6-before.json`
- 工具与文档：`scripts/perf/baseline.mjs`、`docs/performance-final.md`（新）、`docs/performance-p0-baseline.md`

注意：工作区里 `main.tsx`、`Conversation.tsx`、`storage.rs`、`tasks.rs`、`style.css` 等文件同时包含此前其它未提交改动（Office 选区、文档会话、provider/memory 等）与性能改动，提交时不能整文件盲提；建议按 hunk 分组或按主题合并后提交（见下）。

建议的 commit 划分（仅供下一个会话执行；本阶段不创建 commit）：

1. `perf: store subagent messages and transcripts incrementally`：P4/P5 的 core/storage/sql/媒体与 `storage.rs` 中相关 hunk、`crates/server/src/web/tasks.rs` 中相关 hunk、`tests/subagent-storage-consistency.test.mjs`、`tests/crash-recovery-matrix.test.mjs` 相关新增。
2. `perf: batch subagent saves with runtime journal writes`：P7 后端 `storage/runtime.rs`、`storage.rs` 中 SubagentJob/PreparedTranscript/prepare 事务外准备与备份、`pending_tool_results`/事件裁剪相关 hunk。
3. `perf: cache history turns and coalesce stream updates`：P6/P7 前端 `turns.ts`、`streamQueue.ts`、`taskRuntime.ts`、`transcript.ts`、`main.tsx`、`Conversation.tsx`、`Answer.tsx`、`AnswerMarkdown.tsx`、相关 CSS hunk 与 `tests/conversation-turns.test.mjs`、`tests/stream-batching.test.mjs`。
4. `perf: add P4-P8 baselines and final report`：`scripts/perf/baseline.mjs`、`docs/performance-final.md`、`docs/performance-p0-baseline.md`、剩余新基线 JSON。
5. 其余既有未提交改动（Office/文档会话/内存与搜索/Office 工具、docs、scripts、tests 等约 200+ 文件）单独按主题整理为一个或多个 commit（不要把本阶段的性能测试与文档与其混在一起；`git status --porcelain` 的完整清单以当前工作区为准）。

## 9. 备注

- 所有测量都使用隔离临时 `HOME`/工作区与本地 127.0.0.1 SSE mock，不访问真实 Provider；未设置 `HARNESS_TEST_LIVE_MODEL`。
- 基线期间没有并发运行构建/测试；测量前执行了 `pnpm build:ui` 与 `cargo build -p harness`，`target/debug/harness` 为最新。
- 本文数值均取自 `docs/performance/baselines/20270102T054316Z.json` 与 `docs/performance/baselines/` 下各阶段记录；跨运行的小幅波动（±1–5%）属正常噪声。
