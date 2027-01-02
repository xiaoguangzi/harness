# 最后统一 commit 的改动清单与划分建议

生成时间：2027-01-02（P8 汇总完成时）。工作区共有 **265** 个未提交条目（P0–P3 已提交文件不在此清单里）。本文件是给下一次会话执行统一 commit + push 的清单；P8 未创建任何 commit，也未 stash/checkout/reset。

## 1. 本次性能优化（P4–P8）相关、尚未提交的文件

> 其中标 `混合` 的文件同时包含此前其它未提交改动，提交时需要按 hunk 拆分或并入对应主题，不能整文件盲提。

| 文件 | 状态 | 说明 |
|---|---|---|
| `apps/web/src/Answer.tsx` | M | 混合 |
| `apps/web/src/AnswerMarkdown.tsx` | M | 混合（P2 之上 + P6/P7） |
| `apps/web/src/Conversation.tsx` | M | 混合（P1 之上 + P6/P7 memo/渲染） |
| `apps/web/src/main.tsx` | M | 混合（P6/P7 调度 + 其它 UI 改动） |
| `apps/web/src/style.css` | M | 混合（P6 `.answer.streaming` content-visibility hunk） |
| `apps/web/src/transcript.ts` | M | 混合 |
| `crates/core/src/session/mod.rs` | M | 混合（Backend 能力 + 其它会话改动） |
| `crates/core/src/subagent/mod.rs` | M | 混合 |
| `crates/core/src/subagent/runtime.rs` | M | 混合（P4/P5 SavePlan/Transcript + 其它子代理改动） |
| `crates/server/src/storage.rs` | M | 混合（P4/P5 表/迁移/媒体 + 其它存储改动） |
| `crates/server/src/storage/runtime.rs` | M | 混合（P3 已提交基础上的 P7 微批/事务准备/pending results/裁剪） |
| `crates/server/src/web/tasks.rs` | M | 混合（P7 相关仅部分 hunk） |
| `docs/performance-p0-baseline.md` | M | 性能相关 |
| `scripts/perf/baseline.mjs` | M | 性能相关 |
| `tests/crash-recovery-matrix.test.mjs` | M | 性能相关新增/调整 + 其它测试改动 |
| `apps/web/src/streamQueue.ts` | ?? | 新增 |
| `apps/web/src/taskRuntime.ts` | ?? | 新增 |
| `apps/web/src/turns.ts` | ?? | 新增 |
| `crates/server/src/storage/media.rs` | ?? | 新增 |
| `crates/server/src/storage/media.sql` | ?? | 新增 |
| `docs/performance-final.md` | ?? | 新增 |
| `docs/performance/baselines/20270102T031823Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T034240Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T043122Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T043250Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T050319Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T050633Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T050658Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T050920Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T053716Z.json` | ?? | 新增 |
| `docs/performance/baselines/20270102T054316Z.json` | ?? | 新增 |
| `docs/performance/baselines/p6-before.json` | ?? | 新增 |
| `tests/conversation-turns.test.mjs` | ?? | 新增 |
| `tests/stream-batching.test.mjs` | ?? | 新增 |
| `tests/subagent-storage-consistency.test.mjs` | ?? | 新增 |

## 2. 建议的 commit 划分

1. **P4/P5 存储**：`crates/core/src/session/mod.rs`、`crates/core/src/subagent/runtime.rs`、`crates/server/src/storage.rs`、`crates/server/src/storage/media.rs`、`crates/server/src/storage/media.sql` 中与 subagent items/transcript/媒体/备份/降级导出相关的 hunk；`tests/subagent-storage-consistency.test.mjs`、`tests/crash-recovery-matrix.test.mjs` 相关 hunk。
2. **P7 后端批处理**：`crates/server/src/storage/runtime.rs`、`crates/server/src/storage.rs` 中 SubagentJob/PreparedTranscript/事务外准备/备份事务外执行、`pending_tool_results`、事件裁剪相关 hunk，`crates/server/src/web/tasks.rs` 相关 hunk。
3. **P6/P7 前端**：`apps/web/src/turns.ts`、`streamQueue.ts`、`taskRuntime.ts`、`transcript.ts`、`main.tsx`、`Conversation.tsx`、`Answer.tsx`、`AnswerMarkdown.tsx`、`style.css` 相关 hunk，`tests/conversation-turns.test.mjs`、`tests/stream-batching.test.mjs`。
4. **P8 测量与文档**：`scripts/perf/baseline.mjs`、`docs/performance-final.md`、`docs/performance-p0-baseline.md`、`docs/performance/baselines/` 下所有新增 JSON（P4–P8 记录）。
5. **其余既有改动**：按下面第 3 节的主题分成若干 commit（Office 工具、文档会话、模型/记忆/设置、Agent 核心、Server/CLI、前端其余、构建配置、文档、测试与脚本等）。不要与性能优化混在同一个 commit。
6. 最后统一 push（分支 `codex/harness-refactor`）。

## 3. 其余未提交文件（按主题分组，共 230 项）

### 工作区文档会话 / Office 编辑器（crates/workspace documents、web workspace、文档测试）（47）

- [M] `apps/web/src/workspace/AgentPane.tsx`
- [M] `apps/web/src/workspace/OfficeEditor.tsx`
- [M] `apps/web/src/workspace/Panel.tsx`
- [M] `apps/web/src/workspace/Pdf.tsx`
- [M] `apps/web/src/workspace/Preview.tsx`
- [M] `apps/web/src/workspace/Structured.tsx`
- [M] `apps/web/src/workspace/Terminal.tsx`
- [M] `apps/web/src/workspace/documents.ts`
- [D] `apps/web/src/workspace/officeRich.ts`
- [M] `apps/web/src/workspace/panel.css`
- [M] `apps/web/src/workspace/state.ts`
- [M] `crates/workspace/src/documents/drafts.rs`
- [M] `crates/workspace/src/documents/leases.rs`
- [M] `crates/workspace/src/documents/mod.rs`
- [M] `crates/workspace/src/documents/office.rs`
- [M] `crates/workspace/src/documents/office_ops.rs`
- [M] `crates/workspace/src/documents/oplog.rs`
- [M] `crates/workspace/src/documents/p3_tests.rs`
- [M] `crates/workspace/src/documents/p4_tests.rs`
- [M] `crates/workspace/src/documents/zip_guard.rs`
- [M] `docs/plan-document-session.md`
- [M] `packages/sdk/src/workspace.ts`
- [M] `tests/agent-documents.test.mjs`
- [M] `tests/documents.test.mjs`
- [??] `apps/web/src/workspace/DocxEditor.tsx`
- [??] `apps/web/src/workspace/DocxPreview.tsx`
- [??] `apps/web/src/workspace/SheetPreview.tsx`
- [??] `apps/web/src/workspace/Slides.tsx`
- [??] `apps/web/src/workspace/SlidesPreview.tsx`
- [??] `apps/web/src/workspace/UniverGrid.tsx`
- [??] `apps/web/src/workspace/XlsxWorkbench.tsx`
- [??] `apps/web/src/workspace/docxModel.ts`
- [??] `apps/web/src/workspace/office-codex.css`
- [??] `apps/web/src/workspace/slides.css`
- [??] `apps/web/src/workspace/univerXlsx.ts`
- [??] `apps/web/src/workspace/xlsxModel.ts`
- [??] `crates/workspace/src/documents/capabilities.rs`
- [??] `crates/workspace/src/documents/docx_validate.rs`
- [??] `crates/workspace/src/documents/p1_tests.rs`
- [??] `crates/workspace/src/documents/p2_office_tests.rs`
- [??] `crates/workspace/src/documents/p3_excel_tests.rs`
- [??] `crates/workspace/src/documents/p5.rs`
- [??] `crates/workspace/src/documents/ppt_validate.rs`
- [??] `crates/workspace/src/documents/rollout.rs`
- [??] `crates/workspace/src/documents/txn.rs`
- [??] `crates/workspace/src/documents/xlsx_validate.rs`
- [??] `tests/fixtures/`

### Office 工具与文档（Office/PPTX/DOCX/XLSX、office-p0~p5）（36）

- [M] `crates/core/src/tools/office_author/kit/harness_office/__init__.py`
- [M] `crates/core/src/tools/office_author/kit/harness_office/docx_helpers.py`
- [M] `crates/core/src/tools/office_author/kit/harness_office/verify.py`
- [M] `crates/core/src/tools/office_author/mod.rs`
- [M] `crates/core/src/tools/office_author/runtime.rs`
- [M] `skills/office/docx/SKILL.md`
- [M] `skills/office/pdf/SKILL.md`
- [M] `skills/office/pptx/SKILL.md`
- [M] `skills/office/xlsx/SKILL.md`
- [M] `tests/office-edit.test.mjs`
- [M] `tests/office-rich-edit.test.mjs`
- [??] `crates/core/src/tools/office_author/kit/harness_office/docx.cjs`
- [??] `crates/core/src/tools/office_author/kit/harness_office/docx_engine.NOTICE`
- [??] `crates/core/src/tools/office_author/kit/harness_office/docx_engine.cjs`
- [??] `crates/core/src/tools/office_author/kit/harness_office/genoffice.NOTICE`
- [??] `crates/core/src/tools/office_author/kit/harness_office/genoffice.cjs`
- [??] `crates/core/src/tools/office_author/kit/harness_office/slides.cjs`
- [??] `crates/core/src/tools/office_author/kit/harness_office/xlsx.cjs`
- [??] `crates/core/src/tools/office_author/kit/harness_office/xlsx_gateway.NOTICE`
- [??] `crates/core/src/tools/office_author/kit/harness_office/xlsx_gateway.cjs`
- [??] `docs/office-p0/`
- [??] `docs/office-p2/`
- [??] `docs/office-p3/`
- [??] `docs/office-p4/`
- [??] `docs/office-p5/`
- [??] `scripts/office-guides.py`
- [??] `scripts/office-p0/`
- [??] `scripts/office-p5/`
- [??] `scripts/test_office_helpers.py`
- [??] `tests/office-p0.test.mjs`
- [??] `tests/office-p2-desktop.test.mjs`
- [??] `tests/office-p2.test.mjs`
- [??] `tests/office-p3.test.mjs`
- [??] `tests/office-p4.test.mjs`
- [??] `tests/office-p5.test.mjs`
- [??] `tests/pptx-canvas.test.mjs`

### Agent 核心 / 工具 / 安全（既有改动）（35）

- [M] `crates/core/src/agent/calls.rs`
- [M] `crates/core/src/agent/compact/handoff.rs`
- [M] `crates/core/src/agent/compact/mod.rs`
- [M] `crates/core/src/agent/compact/summary.rs`
- [M] `crates/core/src/agent/compact/tests.rs`
- [M] `crates/core/src/agent/fold.rs`
- [M] `crates/core/src/agent/mod.rs`
- [M] `crates/core/src/agent/steer.rs`
- [M] `crates/core/src/agent/usage.rs`
- [M] `crates/core/src/security/permissions.rs`
- [M] `crates/core/src/security/shell.rs`
- [M] `crates/core/src/session/checkpoint.rs`
- [M] `crates/core/src/session/trajectory_tests.rs`
- [M] `crates/core/src/setup.rs`
- [M] `crates/core/src/subagent/worktree.rs`
- [M] `crates/core/src/subagent/worktree/allocator.rs`
- [M] `crates/core/src/tools/bash.rs`
- [M] `crates/core/src/tools/code/engine.rs`
- [M] `crates/core/src/tools/code/mod.rs`
- [M] `crates/core/src/tools/code/prelude.js`
- [M] `crates/core/src/tools/documents.rs`
- [M] `crates/core/src/tools/edit.rs`
- [M] `crates/core/src/tools/glob.rs`
- [M] `crates/core/src/tools/grep.rs`
- [M] `crates/core/src/tools/mod.rs`
- [M] `crates/core/src/tools/mode.rs`
- [M] `crates/core/src/tools/read.rs`
- [M] `crates/core/src/tools/snapshot.rs`
- [D] `crates/core/src/tools/todo.rs`
- [M] `crates/core/src/tools/write.rs`
- [??] `crates/core/src/agent/calls/`
- [??] `crates/core/src/agent/compact/install.rs`
- [??] `crates/core/src/agent/compact/plan.rs`
- [??] `crates/core/src/tools/file_focus.rs`
- [??] `crates/core/src/tools/media.rs`

### 模型供应商 / 记忆 / 设置 / 提示词（既有改动）（22）

- [M] `crates/core/src/llm/advisor.rs`
- [M] `crates/core/src/llm/anthropic.rs`
- [M] `crates/core/src/llm/config.rs`
- [M] `crates/core/src/llm/http.rs`
- [M] `crates/core/src/llm/manage.rs`
- [M] `crates/core/src/llm/mod.rs`
- [M] `crates/core/src/llm/openai.rs`
- [M] `crates/core/src/llm/openai_chat.rs`
- [M] `crates/core/src/llm/trace.rs`
- [M] `crates/core/src/memory.rs`
- [M] `crates/core/src/mentions.rs`
- [M] `crates/core/src/prompt/init.md`
- [M] `crates/core/src/prompt/mod.rs`
- [M] `crates/core/src/prompt/system.md`
- [M] `crates/core/src/settings.rs`
- [M] `crates/server/src/web/memory.rs`
- [D] `crates/server/src/web/memory/consolidate.md`
- [D] `crates/server/src/web/memory/extract.md`
- [D] `crates/server/src/web/memory/learning.rs`
- [D] `crates/server/src/web/memory/schema.sql`
- [??] `crates/core/src/prompt/instructions.rs`
- [??] `crates/server/src/web/memory/retire_learning.sql`

### 测试与脚本（其余既有改动）（21）

- [M] `scripts/build-app.mjs`
- [M] `tests/background.test.mjs`
- [M] `tests/browser.test.mjs`
- [M] `tests/capabilities.test.mjs`
- [M] `tests/code-mode.test.mjs`
- [M] `tests/commands.test.mjs`
- [M] `tests/deliveries.test.mjs`
- [M] `tests/memory.test.mjs`
- [M] `tests/office.test.mjs`
- [M] `tests/orchestrator.test.mjs`
- [M] `tests/runtime-desktop.test.mjs`
- [M] `tests/runtime-model.test.mjs`
- [M] `tests/session-tools.test.mjs`
- [M] `tests/subagents.test.mjs`
- [M] `tests/support/runtime.mjs`
- [M] `tests/trace-recovery.test.mjs`
- [M] `tests/trajectory-timing.test.mjs`
- [M] `tests/trajectory.test.mjs`
- [??] `tests/advisor.test.mjs`
- [??] `tests/instructions.test.mjs`
- [??] `tools/`

### 前端（其余既有改动：设置、供应商、记忆、导航等）（19）

- [M] `apps/web/src/ArchivedSessions.tsx`
- [M] `apps/web/src/Navigation.tsx`
- [M] `apps/web/src/NotificationsPanel.tsx`
- [M] `apps/web/src/RuntimeMenu.tsx`
- [M] `apps/web/src/SettingsDialog.tsx`
- [M] `apps/web/src/SubagentTree.tsx`
- [M] `apps/web/src/Trajectory.tsx`
- [M] `apps/web/src/capabilities/Capabilities.tsx`
- [M] `apps/web/src/capabilities/Memory.tsx`
- [M] `apps/web/src/capabilities/Plugins.tsx`
- [M] `apps/web/src/capabilities/TaskActivity.tsx`
- [M] `apps/web/src/capabilities/style.css`
- [M] `apps/web/src/deliveries.ts`
- [M] `apps/web/src/projects.css`
- [M] `apps/web/src/sessions.ts`
- [M] `apps/web/src/settings.css`
- [M] `apps/web/src/trajectoryModel.ts`
- [??] `apps/web/src/ScrollTitle.tsx`
- [??] `apps/web/src/answer.css`

### Server CLI / Web / 存储（其余既有改动）（17）

- [M] `crates/server/src/cli/calls.rs`
- [M] `crates/server/src/cli/clipboard.rs`
- [M] `crates/server/src/cli/commands.rs`
- [M] `crates/server/src/cli/json.rs`
- [M] `crates/server/src/cli/mod.rs`
- [M] `crates/server/src/cli/parse.rs`
- [M] `crates/server/src/cli/print.rs`
- [M] `crates/server/src/cli/sessions.rs`
- [M] `crates/server/src/cli/terminal.rs`
- [M] `crates/server/src/main.rs`
- [M] `crates/server/src/office_mcp.rs`
- [M] `crates/server/src/web/artifacts.rs`
- [M] `crates/server/src/web/history.rs`
- [M] `crates/server/src/web/library.rs`
- [M] `crates/server/src/web/mod.rs`
- [M] `crates/server/src/web/sessions.rs`
- [M] `crates/server/src/web/workspace.rs`

### 文档（其余既有改动）（15）

- [M] `README.md`
- [M] `README.zh-CN.md`
- [M] `docs/refactor.md`
- [M] `docs/trajectory-timing.md`
- [??] `AGENTS.md`
- [??] `docs/agent.md`
- [??] `docs/cli.md`
- [??] `docs/desktop-api.md`
- [??] `docs/desktop.md`
- [??] `docs/hooks.md`
- [??] `docs/layout.md`
- [??] `docs/permissions.md`
- [??] `docs/plugins.md`
- [??] `docs/settings.md`
- [??] `docs/tools.md`

### 构建配置 / Desktop / 依赖（11）

- [M] `Cargo.lock`
- [M] `apps/desktop/main/background.ts`
- [M] `apps/desktop/main/main.ts`
- [M] `apps/desktop/main/proxyRules.ts`
- [M] `apps/desktop/tsconfig.json`
- [M] `apps/web/package.json`
- [M] `apps/web/tsconfig.json`
- [M] `crates/core/Cargo.toml`
- [M] `crates/server/Cargo.toml`
- [M] `package.json`
- [M] `pnpm-lock.yaml`

### 其他（4）

- [M] `crates/workspace/src/scheduling.rs`
- [M] `crates/workspace/src/spill.rs`
- [M] `crates/workspace/src/terminal.rs`
- [M] `crates/workspace/src/watch.rs`

### SDK（2）

- [M] `packages/sdk/src/client.ts`
- [M] `packages/sdk/src/events.ts`

### 临时输出（注意：一般不应提交，建议确认后忽略或删除）（1）

- [??] `outputs/`

## 4. 备注

- `outputs/`、`tools/` 等目录请先确认是否应提交（可能包含本地生成物/第三方工具）；`tools/docx`、`tools/pptx`、`tools/xlsx` 等若为本地安装产物，考虑加入 `.gitignore` 而非提交。
- `docs/performance-final.md` 第 8 节记录了性能文件分组与回退方式；`docs/performance-p0-baseline.md` 第 8 节记录了 P8 口径补充。
- 提交前建议再跑一次最小相关测试（崩溃矩阵、subagent-storage-consistency、前端三项测试），并确认没有任何测量残留进程。
