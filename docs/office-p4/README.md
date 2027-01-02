# Harness Office 第二阶段 P4（D Word）说明

本目录只追加 P4 说明；P0 基线（`docs/office-p0/`）与 P1/P2/P3 代码语义保持不变。

## 范围与实现位置

| 项 | 实现位置 | 状态 | 说明 / 未验证 |
| --- | --- | --- | --- |
| 受控 docx-engine 离线打包 | `tools/docx/`（`package.json`、`package-lock.json`、`build.mjs`）、`crates/core/src/tools/office_author/kit/harness_office/docx_engine.cjs`、`docx_engine.NOTICE` | 已实现 | 从 GenOffice 固定提交 `690a9710a6edd97536476c8cb89598fdbc6caa80`（干净工作树）用 esbuild 打包 `parseDocx` / `saveDocx` / `buildBlankDocx` / `scanBody` / `assertZipWithinLimits` / `generateParagraphXml` / `generateTableModelXml` / `mergeRPrModel` / `patchTableCellTexts` / `patchDrawingExtent`。构建期依赖 `esbuild 0.28.2`、`jszip 3.10.1`、`fast-xml-parser 5.12.1`、`opentype.js 2.0.0`、`bidi-js 1.0.3`、`polygon-clipping 0.15.7`、`utif2 4.1.0`，`tools/docx/package-lock.json` 固定；运行时只加载内嵌 bundle，不从 npm 拉包、不联网 |
| 受限 Node 子进程（docx.cjs） | `crates/core/src/tools/office_author/kit/harness_office/docx.cjs`、`crates/core/src/tools/office_author/runtime.rs`（`parse_docx_view` / `apply_docx_txn` / `validate_docx_action`） | 已实现 | 子进程仅接收字节 + 白名单 JSON 动作（`parse` / `apply`），`env_clear`、私有临时目录、`--max-old-space-size=512`、超时 20s、并发槽 2、输入 32MiB / 输出 32MiB / 元数据 2MiB、stdout 64KiB；不接收路径/脚本/网络参数；动作字段逐项白名单（`validate_docx_action`） |
| parseDocx 视图 | `docx.cjs` `parseCommand`、`crates/server/src/web/workspace.rs` `GET /documents/docx-view`、`packages/sdk` `docxView` / `DocxView` / `DocxBlock` 类型 | 已实现 | 返回块（段落/标题/列表/表格/图片/passthrough）、runs（bold/italic/underline/color/underlineStyle/size/字体由 rawRPr 保留）、样式、编号、表格（行/列/单元格 richParas/合并/嵌套/protected）、媒体、超链接、HTML 节与页眉页脚文本（`sections.page`/`headerText`/`footerText`/`headerParas`）、批注/脚注/域/修订/内容控件/公式/altChunk 等保护信息、稳定块 ID（`w14:paraId` 或内容指纹，与 Rust `docx_block_ids` 一致；表格 `tbl-<sha12>`；图片/占位 `blk-<docxIndex>`）。视图绑定 `revision`：请求旧版本返回 `stale:true` 且不带块 |
| saveDocx 完整有序 SaveBlock 计划 | `docx.cjs` `buildSavePlan` / `applyAction`、`docx_engine.cjs` `saveDocx` | 已实现 | 每个动作都从当前解析的原始块列表构造**完整有序**计划：未改块 `{kind:'original', docxIndex}` 原样保留，变更块局部 `generated` 或 `xml`（表格单元格/表格行列/图片尺寸在原 XML 上补丁）。不会只发送改动段落；动手改只有请求的块变化，其余块、页眉页脚、媒体、关系、节属性按原字节保留 |
| Rust 独立校验（保真拒绝） | `crates/workspace/src/documents/docx_validate.rs`、`txn.rs`（`validate_candidate` / `docx_action_for` / `docx_validate_action`） | 已实现 | 自己重新打开 base/candidate 两个 ZIP，逐条目摘要比较；允许变化部件仅限：`word/document.xml`、`docProps/core.xml`（仅 `dcterms:modified`/`cp:revision` 文本可差，其余逐字节相等）、以及仅 `insertParagraph` 时的 `word/numbering.xml` / numbering rels / document rels / `[Content_Types].xml`（**仅允许追加**原有条目逐元素相等）。body 顶层元素顺序逐项比对：未改块必须字节相等且顺序不变；删除块仅允许请求的段落；插入块仅允许在请求锚点后/前出现一个 `w:p` 且文本与请求一致；格式/样式/列表类改动要求文本不变、仅对应 `rPr`/`pPr` 变化；局部改字保留受保护内联结构计数（drawing/pict/object/commentRange/footnoteReference/fldChar/instrText/ins/del/rPrChange/oMath/bookmark/sdt）；表格单元格改动只允许目标单元格文本、其余单元格与表格骨架字节不变；图片尺寸仅允许 `cx`/`cy` 且值等于请求；文本改动后的段落文本与请求一致。无法证明保真一律 `InputRejected` 拒绝整次操作，绝不覆盖 |
| 文档事务接线 | `crates/workspace/src/documents/capabilities.rs`、`mod.rs`（`DocOpKind` 新变体）、`txn.rs`、`oplog.rs`、`crates/server/src/web/workspace.rs`（`RestrictedNodeEngine` 按 op 分派 DOCX） | 已实现 | DOCX Node 后端开放动作：`set_run_format`、`set_paragraph_style`、`insert_paragraph`、`delete_paragraph`、`set_table_cell`、`replace_text_range`、`format_text_range`、`replace_paragraph_runs`、`merge_paragraphs`、`set_image_size`、`split_paragraph`、`replace_table_cell_runs`、`table_edit`、`replace_paragraph_list`。Rust 后端（默认）语义与 P1 前完全一致；Node 会话一次事务一个动作（沿用 P1/P2/P3 约束），`op_id` 自动加 `docx:` 前缀以进入 DOCX 校验分支。prepare → 候选（TTL、过期拒绝、版本复核、幂等返回）→ commit（草稿恢复、撤销、`undo_last_change`/`undo_last_ai` 产生新版本）全部沿用 P1。不支持动作（`replace_office_blocks` 等）在 capability 表明确拒绝；同会话写入后端锁定不可切换 |
| 锚点与保护（UTF-16 ↔ Rust 字节） | `txn.rs` `utf16_slice` / `check_docx_range_anchor` / `check_grapheme_boundary`、`docx.cjs` `fixBoundary` / `runRangeEditable` / `hardProtected` | 已实现 | 选区协议 `Selection`/`SelectionOp` 新增 `start`/`end`（UTF-16 码元）/`expected_text`；前端按 JS 字符串 slice 生成，Rust 用 `utf16_slice` 换算并拒绝切在代理对中间；`check_grapheme_boundary` 拒绝切在组合字符/emoji ZWJ/VS16/肤色修饰序列中间；`expected_text`（或其 sha256）必须是当前块文本对应区间；重复段落用稳定块 ID 区分（`w14:paraId` 或指纹后缀），锚点缺失/重复/重排/文本变化都拒绝，绝不模糊定位。批注、域、脚注、超链接、内容控件、修订、公式、图片（含浮动/元文件）等以可见只读占位显示（`docxPlaceholder`/`docxImage protected`），解析阶段与保存前校验都拒绝无提示改写 |
| 前端连续富文本编辑器（Tiptap） | `apps/web/src/workspace/DocxEditor.tsx`、`docxModel.ts`、`OfficeEditor.tsx`（`DocxDocxSwitch` + 错误边界 + 兼容回退）、`panel.css` | 已实现 | 依赖 `@tiptap/core`、`@tiptap/pm`、`@tiptap/starter-kit`、`@tiptap/extension-underline`、`@tiptap/extension-text-style`、`@tiptap/extension-table(-row/-cell/-header)` 均为 `3.35.3`（pnpm 安装，`apps/web/package.json` 与 `pnpm-lock.yaml` 已更新）。最小 schema：段落/标题 1-4/项目符号/编号列表/表格/自定义 `docxImage`/`docxPlaceholder`，mark 为 bold/italic/underline/textStyle color。支持连续选择文字、局部粗体/斜体/下划线/颜色、Enter 分段、Backspace 合并（PM 原生回退 `merge_paragraphs`/`split_paragraph`/`delete_paragraph`/`insert_paragraph` diff）、标题/正文、列表切换、表格加/删行/列（`table_edit`）、表格单元格富文本（`replace_table_cell_runs`）、图片显示（data URL）与尺寸改动（`set_image_size`）、跨段复制粘贴（PM 原生）。中文 IME：`compositionstart`/`compositionend` 期间不提交 diff，组合结束后再对齐提交。连续编辑器挂载失败或 `docx` 视图不可用时自动回退到旧版按段 `DocxEditor`（保留 `.docx-editor`/`.docx-block` 旧类与旧行为） |
| AI 选区与固定动作回放 | `state.ts` `useDocxSelection`、`DocxEditor.tsx`（"交给 AI"、AI 加粗选区、AI 缩短选区、撤销上一步、撤销 AI）、`documents.ts`（`makeDocxSelectionTag`、`docxSelectionFresh`、`replayDocxBold`、`replayDocxShorten`、`shortenText`）、`main.tsx` 输入框 chip、`OfficeEditor.tsx` 候选栏（变更对象列表） | 已实现（结构动作可用；真实模型未调用） | 复用 P1 选区协议与 P3 输入框引用：Word 选文生成 `[[Word选区 path › blockId [start..end]「expected_text」]]` 可移除标签（不自动发送）；`docxSelectionFresh` 校验 IME 未组合、版本一致、块存在、区间文本一致。固定动作：`replayDocxBold` = `format_text_range`（只把选中“21:00”加粗）；`replayDocxShorten` = `replace_text_range`（缩短选中段，`shortenText` 按标点/比例确定性缩短）；两者都走 `prepareDocumentTransaction` 生成候选（不自动写），顶部候选栏接受/拒绝/差异（变更部件 + 变更对象）与撤销 AI/撤销上一步；各行操作是独立版本，撤销其中一步不影响另外两步与表格顺序 |
| 分页与第二阶段标记 | `DocxEditor.tsx` 页面提示、`docx.cjs` `sectionView` | 部分/近似 | 读取 `sectPr` 的纸张/方向/页边距与默认页眉页脚文本，按近似 A4/页面尺寸（twips/15=px）渲染纸张框；不做精确分页计算（未移植 `pagination.ts`），界面明确标注“近似排版…不保证与 Microsoft Word 分页一致”。未将未完成部分标为已验证 |
| 桌面代理规则 | `apps/desktop/main/proxyRules.ts` | 已实现 | 代理白名单加入 `documents/docx-view` |
| 兼容层保留 | `OfficeEditor.tsx` 旧 `DocxEditor`、`documents.ts` 旧 `replace_office_blocks` 流程、`capabilities.rs` Rust 后端旧动作 | 保持 | 旧测试与回退路径不改语义 |

## 引擎/协议命令（本次未运行测试）

```sh
node tools/docx/build.mjs /path/to/clean-genoffice-690a971   # 重建 docx_engine.cjs（已运行成功）
node --check crates/core/src/tools/office_author/kit/harness_office/docx.cjs
cargo check -p harness-workspace -p harness-core -p harness   # 通过
pnpm --filter @harness/web exec tsc --noEmit                 # 通过
```

## 本次实际执行的检查（非测试）

- 只读探针（非测试套件）：用 `node` 对 `tests/fixtures/office-p0/baseline/青禾试点.docx` 直接调用 `docx.cjs`，确认 `applyAction` 对 `replaceRange`（19..24 的 “21:00” 加粗）/`formatRange`/`replaceRuns`/`setStyle`/`insertParagraph`/`deleteParagraph`/`mergeParagraphs`/`setTableCell`/`splitParagraph`/`setList`/`tableEdit` 均能生成候选并重新解析；其中局部加粗的 ZIP 条目差异仅 `docProps/core.xml` 与 `word/document.xml`，媒体/关系/节未变。
- **未运行任何测试**（按用户最新指示）：`cargo test`、`node --test`、verify/capability/bench、桌面/浏览器测试均未执行。新增的 `tests/office-p4.test.mjs` 未运行。

## 明确未验证 / 未实现

- **真实 Microsoft Word / Office 打开与保真**：未验证（只用 OOXML 结构与引擎重开/差异探针）；不声称已通过真实 Office 验证。LibreOffice 校样路径本次未运行。
- **真实大模型调用**：未调用；AI 选区动作使用固定动作回放（`format_text_range` 加粗 / `replace_text_range` 缩短）。
- **精确分页**：未实现（未移植 `pagination.ts`、本地字体度量、孤行/标题跟随/跨页表格/手工分页）；仅近似纸张/页边距/页眉页脚显示，界面已标注。表格跨页/浮图/复杂分节排版不保证。
- **图表、SmartArt、文本框、OLE、公式（OMML）、内容控件、修订接受/拒绝、批注编辑**：未实现，作为可见受保护占位/只读显示；修改它们会被拒绝而不是覆盖。
- **跨段粘贴**：由 ProseMirror 原生处理为新的段落/合并 diff；粘贴图片/超链接内容未做 DOCX 新对象生成（会被判为不支持并回退/拒绝）。
- **列表编号定义复用**：新建列表使用新 `numId`（如 `1001`），复用已有编号定义尚未在 UI 中选择；缩进层级 UI 仅默认 0 级。
- **表格行列结构修改**：插入/删除行列经 `table_edit` 重建目标表格 XML（`generateTableModelXml`），只保留 `TableModel` 建模的属性；复杂表格样式/合并单元格在结构编辑时可能降级（`table_skeleton` 校验对未建模变化会拒绝）。
- **取消/编辑中修改**：连续编辑器每次 diff 后逐动作提交；动作之间若遇到版本冲突会保留旧视图并提示重新加载（沿用 P1），不保证多动作中途失败的原子回滚（每个动作是一个候选/版本）。
- **性能**：未测量冷/热打开、输入延迟、候选耗时；`parseDocx` 每次按 revision 重新调用子进程。
- **旧版兼容编辑器**：仍按段输入；其 `replace_office_blocks` 路径保持原 Rust 行为，不受 P4 校验影响（Node 后端明确拒绝该动作）。
- `docs/office-p0/` 基线结论与文件未改动；`genoffice.cjs` / `genoffice.NOTICE` / `xlsx_gateway.cjs` / `slides.cjs` / `xlsx.cjs` 未改动（P4 仅新增 `docx.cjs`、`docx_engine.cjs`、`docx_engine.NOTICE`）。

## 本次新增/修改文件清单

- 新增：`tools/docx/{package.json,package-lock.json,build.mjs}`；`crates/core/src/tools/office_author/kit/harness_office/{docx.cjs,docx_engine.cjs,docx_engine.NOTICE}`；`crates/workspace/src/documents/docx_validate.rs`；`apps/web/src/workspace/{DocxEditor.tsx,docxModel.ts}`；`docs/office-p4/README.md`。
- 修改：`crates/core/src/tools/office_author/runtime.rs`（内嵌 docx.cjs/docx_engine.cjs、解析/应用/校验函数、KIT_FILES）；`crates/workspace/src/documents/{mod.rs,capabilities.rs,txn.rs,oplog.rs,office.rs}`（DOCX op 变体与字段、能力表、action 构建/锚点/utf16 换算、独立校验接线、日志摘要、block id 可见性）；`crates/server/src/web/workspace.rs`（`/documents/docx-view`、`RestrictedNodeEngine` DOCX 分派）；`packages/sdk/src/workspace.ts`（DOCX 视图/选区/动作字段与 `docxView`）；`apps/web/src/workspace/{OfficeEditor.tsx,documents.ts,state.ts,panel.css}`、`apps/web/src/main.tsx`（连续编辑器与回退、选区和输入框引用、AI 候选栏、样式）；`apps/desktop/main/proxyRules.ts`（`documents/docx-view` 代理）；`apps/web/package.json` + `pnpm-lock.yaml`（Tiptap 3.35.3 依赖）。未运行 `tests/` 中任何测试。
