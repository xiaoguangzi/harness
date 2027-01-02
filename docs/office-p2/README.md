# Harness Office 第二阶段 P2（B1 PPT + A1/A2）说明

本目录只追加 P2 说明；P0 基线结论（`docs/office-p0/`，含 `acceptance.md`）保持不变。

## 范围与状态

| 项 | 实现位置 | 状态 | 未验证/说明 |
| --- | --- | --- | --- |
| PPT 生成优化（outline/stage-check、主题、结构阻断、逐页 review + 最多两轮 applyPagePatch） | `crates/core/src/tools/office_author/kit/harness_office/slides.cjs`、`skills/office/pptx/SKILL.md`、`crates/core/src/tools/office_author/mod.rs` | 已实现并有单元/集成测试 | 真实大模型生成未调用；测试用固定 spec 与固定动作回放 |
| PPT 检查/诊断（版本绑定、原件已有 vs 本次新增、结构检查、字体状态） | `slides.cjs` `diagnoseDeck`；`crates/server/src/web/workspace.rs` `GET /documents/diagnose`；`packages/sdk` `diagnoseDocument`；`apps/web/src/workspace/Slides.tsx` 诊断面板 | 已实现并测试 | 不运行真实 Microsoft Office；诊断基于 GenOffice 渲染/几何检查与 OOXML 结构检查 |
| PPT 预览与编辑（富文本、插入、多选/对齐/吸附/层级、幻灯片复制/删除/新增/排序） | `Slides.tsx`、`slides.cjs` `applyTxn` | 已实现（结构/插入/格式动作仅在受限 Node 引擎会话中开放） | 原生图表/表格数据编辑未实现，UI 明确降级提示 |
| 拖动/吸附语义 | `Slides.tsx` | 拖动仅在松手提交一次；移动阈值 2px；吸附（网格 10 单位 + 中线）默认关闭，由工具栏“吸附”手动开启，且只对位移增量吸附（不改变未吸附对象的原始偏移） | — |
| 人机协作闭环（第 4 页手改标题 → AI 只缩短“人力成本” → 差异/接受/拒绝/撤销 AI 不撤手改/保存重开/未选页不变） | `Slides.tsx`、`documents.ts`、`txn.rs`、`runtime.rs`、`workspace.rs` | 已实现并在 CSV/HTTP/桌面三层测试 | 真实模型未调用；AI 动作为固定动作回放（`人力成本`→`人力`） |
| 选区身份（creationId 优先，回退 shape_id/名称/内容摘要）与 IME composition 门控 | `txn.rs` `check_pptx_scope`/`locate_pptx_target`、`Slides.tsx`、`documents.ts` `canSendSelectionToAi` | 已实现并测试 | — |
| 受限 Node 引擎白名单动作（setText 含富文本、setTransform、setFont、reorderElement、addElement、duplicateSlide、deleteSlide、addBlankSlide、moveSlide） | `slides.cjs` `applyTxn`、`runtime.rs` `apply_slides_txn`、`capabilities.rs`、`txn.rs`、`ppt_validate.rs` | 已实现：dryRun precheck → 原子副本 → savePptx → 重开验证 → Rust 独立校验；超时 20s、输出 64KB/32MB、输入/字段白名单保留 | 真实 Node 引擎端到端已由 `tests/office-p2.test.mjs` 与 `tests/documents.test.mjs` 覆盖；Rust 侧使用脚本化测试替身 |
| 诊断路由版本绑定（旧报告不得覆盖新版本） | `DocumentStore::diagnostic_view`、`workspace.rs` `document_diagnose`、`refreshDiagnosis` | 已实现并测试 | — |

## 运行命令（仅相关测试）

```sh
node --test tests/pptx-canvas.test.mjs
node --test tests/office-p2.test.mjs
node --test tests/office-p2-desktop.test.mjs
node --test tests/documents.test.mjs
node --test tests/office-p0.test.mjs
node scripts/office-p0/capability-check.mjs
cargo test -p harness-workspace documents::
pnpm --filter @harness/web exec tsc --noEmit
pnpm --filter @harness/web build
cargo build -p harness
```

## 明确未验证

- 真实 Microsoft PowerPoint / Office 的打开与渲染：未验证（仅用 OOXML 结构/几何检查、GenOffice 渲染与 python zip 差异验证）。
- 真实大模型生成/改写 PPT：未调用；闭环测试使用固定动作回放与脚本化测试替身。
- 原生图表/表格的数据级编辑：未实现，已在 UI 降级提示。
