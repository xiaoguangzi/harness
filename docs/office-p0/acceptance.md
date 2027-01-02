# Office P0 验收文档（基线与保护）

- 日期：2026-12-30
- 分支：`codex/harness-refactor`，HEAD `dcf1eb3`，工作树含大量未提交 Office 改动（保留原样，未提交 git）
- 依据：`Harness-Office-v2.md` §6 P0 行与“首五个工程日”第 1–2 条
- 验证二进制：`target/debug/harness`，2026-12-30 10:25 CST 构建，sha256 `31d04adab510a9ca8c7656802f5d27ac52cfaa9f45cefa03d6c6a498d35b5473`
  （与 `docs/office-p0/generated/*.json` 中记录一致）；探测时 P1 已并入 `crates/workspace/src/documents/{capabilities.rs,txn.rs,p1_tests.rs}` 与 inspect 路由
- 边界：P0 未修改 P1 并行区：`crates/workspace/src/documents/*`、`crates/server/src/web/workspace.rs`、`crates/core/src/tools/documents.rs`、`packages/sdk/src/*`、
  `apps/web/src/workspace/{OfficeEditor,Preview,documents}.tsx/ts`。P0 未新增前端文案（现有只读/降级文案已覆盖，见 §3）；未提交 git；未运行全量或桌面全量测试。

## 1 样本摘要（`tests/fixtures/office-p0/`，28 个文件）

基线 3 份（由计划目录 `cp -p` 原样复制，哈希未变）与补充 1 份：

| 样本 | 字节 | sha256 | 用途 |
|---|---:|---|---|
| `baseline/青禾图书馆延时开放试点.pptx` | 17006 | `db2ed349ce6ffc48b7b1240a140c66a9d81aa4eb82f792714f87506c543c1772` | P2 验收目标：第 4 页标题/“人力成本”段 |
| `baseline/青禾试点.xlsx` | 5683 | `eccabe920325178a7992cea8f392e54611d83d1bd6629d1da7b8d93f99dde610` | P3 验收目标：B2=38 C2=29 D2=SUM(B2:C2)→67，改 B2=40 目标 69 |
| `baseline/青禾试点.docx` | 37130 | `6f1a1507df79c51f825b6df9cde538f9bc9949a15083d9a358c884562962cfe1` | P4 验收目标：“21:00”加粗、评估段、值班表 |
| `supplemental/青禾-编辑验证.pptx` | 17002 | `b728e71d1efd18dadedcf4fb0f1871d639967f7364c809d0dc380cc670272377` | 上一轮编辑验证产物，仅对照 |

新增可复现样本：`scripts/office-p0/generate_fixtures.py`（Python 3.9+ 标准库，固定 ZIP 时间 2026-01-01，重复运行字节一致，已实测）。
共 24 个：空白 6、边缘 9、异常 9，三格式各至少 2 个空白/2 个边缘/2 个异常。完整 sha256 与预期在 `tests/fixtures/office-p0/manifest.json`。

### 1.1 现有构建对样本的实际行为（`generated/fixture-behavior.json`）

“open”=`GET /api/workspaces/{id}/documents?path=`；“text”=`files/content&mode=text`；“slides”=`mode=slides`；“default”=默认 `files/content`（LibreOffice/文本回退）。

| 样本 | 格式 | open | 块 | 可编辑/只读 | text | slides | default |
|---|---|---|---:|---|---|---|---|
| baseline/青禾图书馆延时开放试点.pptx | pptx | 200 | 22 | 22/0 | 200 text | 200 4 页，无 findings，protected 0 | 200 PDF 108749 B |
| baseline/青禾试点.docx | docx | 200 | 14 | 14/0 | 200 text 445 B | - | 200 PDF 32923 B |
| baseline/青禾试点.xlsx | xlsx | 200 | 28 | 24/4（4 公式格只读） | 200 table 450 B | - | 200 table 文本 |
| blank/pptx/blank.pptx | pptx | 200 | 0 | 0/0 | 200 | 200 1 页 0 节点 | 200 PDF |
| blank/pptx/no-text-shapes.pptx | pptx | 200 | 0 | 0/0 | 200 | 200 1 页 1 节点（无文本框） | 200 PDF |
| blank/xlsx/blank.xlsx | xlsx | 200 | 1 | 0/1（空表骨架块） | 200 `## Sheet: Sheet1\n(empty)` | - | 200 table |
| blank/xlsx/blank-two-sheets.xlsx | xlsx | 200 | 2 | 1/1 | 200 | - | 200 table |
| blank/docx/blank.docx | docx | 200 | 0 | 0/0 | 200 空 | - | 200 PDF |
| blank/docx/single-empty-paragraph.docx | docx | 200 | 1 | 1/0 | 200 空 | - | 200 PDF |
| edge/pptx/complex-text.pptx | pptx | 200 | 3 | 3/0 | 200 | 200 1 页，finding `off_slide`，protected_text 1 | 200 PDF |
| edge/pptx/chart-and-offslide.pptx | pptx | 200 | 2 | 2/0 | 200 | 200 1 页 complex，finding `off_slide` | 200 PDF |
| edge/pptx/missing-xml-part.pptx | pptx | 400 `invalid_input`（未知命名空间 r） | - | - | 400 | 200 2 页（GenOffice 宽容） | 200 PDF |
| edge/xlsx/unicode-protected-formulas.xlsx | xlsx | 200 | 20 | 14/6（`Protected` 表受保护） | 200；`数据 表`/`Protected`，C2=00123、C3=TRUE、C4=#N/A、D2=SUM 无缓存 | - | 200 table |
| edge/xlsx/shared-string-missing.xlsx | xlsx | 400 `invalid_input`（无效的共享字符串） | - | - | 200 `[shared string #9]` | - | 200 table |
| edge/xlsx/date1904.xlsx | xlsx | 200 | 2 | 2/0 | 200 `A1: 1 B1: 45291`（未换算日期） | - | 200 table |
| edge/docx/hyperlink-and-breaks.docx | docx | 200 | 6 | 4/2（超链接段、分页段只读） | 200 含重复段落 | - | 200 PDF |
| edge/docx/deep-inline-and-sdt.docx | docx | 200 | 4 | 4/0（含 sdt 内容） | 200 | - | 200 PDF |
| edge/docx/corrupt-part.docx | docx | 200 | 1 | 1/0（styles.xml 损坏不影响打开） | 200 | - | 200 PDF |
| invalid/pptx/not-a-zip.pptx | pptx | 400 `invalid_input` | - | - | 400 | 400 | 200 PDF（LibreOffice 尽力） |
| invalid/pptx/broken-slide-xml.pptx | pptx | 400 `invalid_input` | - | - | 400 | 400 | 200 PDF |
| invalid/pptx/missing-content-types.pptx | pptx | 200（未校验 Content_Types） | 1 | 1/0 | 200 | 200 1 页 | 200 text 回退 |
| invalid/xlsx/not-a-zip.xlsx | xlsx | 400 `invalid_input` | - | - | 400 | - | 400 |
| invalid/xlsx/missing-workbook.xlsx | xlsx | 200 | 1 | 0/1 | 400（missing part xl/workbook.xml） | - | 400 |
| invalid/xlsx/truncated-sheet.xlsx | xlsx | 400 `invalid_input` | - | - | 400 | - | 400 |
| invalid/docx/not-a-zip.docx | docx | 400 `invalid_input` | - | - | 400 | - | 200 PDF |
| invalid/docx/missing-document.docx | docx | 400 `invalid_input` | - | - | 400 | - | 400 |
| invalid/docx/missing-body-close.docx | docx | 400 `invalid_input` | - | - | 400 | - | 400 |
| supplemental/青禾-编辑验证.pptx | pptx | 200 | 22 | 22/0 | 200 | 200 4 页 | 200 PDF |

观察（记入已知限制）：
- 非 ZIP 的 `.pptx/.docx` 仍会被默认 `files/content` 交给 LibreOffice 并返回 200 PDF；`/documents` 会话正确拒绝 400。前端 Preview 先调默认内容，因此对损坏文件可能显示 LibreOffice 的报错页而不是“校验失败”。
- `missing-content-types.pptx` 与 `missing-workbook.xlsx` 被 DocumentStore 接受（200），但内容读取/文本导出失败（400/文本异常）；P1 校验未覆盖 `[Content_Types].xml` 与 `xl/workbook.xml` 的存在性。
- `missing-xml-part.pptx` 为 XML 前缀未声明的构造缺陷：Rust 打开 400，GenOffice 画布 200、LibreOffice PDF 200，三条路径不一致——保留作降级对照样本。
- 对受保护表 `Protected`，块 `sheet_protected=true`，前端公式栏显示“只读”（`OfficeEditor.tsx:332`），但会话整体 `read_only=false`（写操作时才报 `read_only` 错误）。

## 2 能力矩阵（`docs/office-p0/capabilities.json`，中文说明 `capabilities.zh-CN.md`）

`node scripts/office-p0/capability-check.mjs` 已校验 schema、21 条 UI 文案在对应文件行存在、39 处源码 `file:line` 引用在文件范围内。
本次对基线实测的 `GET /documents/inspect?path=` 返回 `backend: rust`，`allowed_ops` 如下：

| 能力 | PPTX | XLSX | DOCX |
|---|---|---|---|
| inspect | implemented：块含 slide/shape_id/bounds_emu，inspect 返回能力表 | implemented：每格一块，inspect 返回能力表 | implemented：每段一块，含 block_id/style/run 格式/table_ref |
| read | implemented（text/slides） | implemented（table 文本） | implemented（text） |
| preview | partial：GenOffice JSON 画布 + LibreOffice PDF；复杂页/受保护文本降级 | partial：LibreOffice PDF，不重算 | partial：LibreOffice PDF，白纸视图非打印校样 |
| edit | partial：set_shape_text/set_shape_bounds；拒绝混合格式/换行/链接/组合/继承布局 | partial：set_cell/set_formula；受保护表只读；无公式求值 | partial：段落/样式/整段 run 格式/表单元格；无表格结构操作、无 per-run 选区 |
| writeback | partial：save 版本校验，仅重写改动部件 | partial：save 不重算 | partial：save 仅重写 document.xml |
| audit | partial：GenOffice findings + verify.py | partial：verify.py（openpyxl+LO recalc） | partial：verify.py（python-docx） |
| 只读/降级原因 | `unsupported_format`、`lease_conflict`、`too_large`；画布复杂/受保护文本 | `read_only`（sheetProtection）、`unsupported_format`、`lease_conflict` | `unsupported_format`、`read_only_block`（超链接/分页段）、`lease_conflict` |

基线实测 allowed_ops：pptx=`set_text,set_shape_bounds,replace_office_blocks`；xlsx=`set_cell,set_formula,replace_office_blocks`；
docx=`insert_paragraph,delete_paragraph,set_paragraph_style,set_run_format,set_table_cell,replace_office_blocks`。
Node（GenOffice）后端仅在 P1 `capabilities.rs` 中声明 PPTX `set_text`，P0 未端到端验证。

## 3 现状只读/降级文案

现有文案已覆盖降级路径，P0 **未改** `apps/web`（在 P1 改动范围内，避免冲突）。`capabilities.json` 的 `ui_copy` 列出 21 处位置并由 `capability-check.mjs` 防止漂移：
- PPT：`Slides.tsx:257`“此页含复杂对象，使用兼容视图。”、`:120`“画布暂不可用，已切换到兼容模式”、`:267`“复杂文本保留原始排版，请用外部应用修改文字”；兼容文本列表 `OfficeEditor.tsx:464,601,608,615`
- Excel：`OfficeEditor.tsx:305/332`“只读”锁定公式栏、`:325/352`“公式由 Excel 打开时重算”
- Word：`OfficeEditor.tsx:453`“没有可编辑的段落”、`:398`删除段落无法界面撤销
- 共用：租约只读条（`OfficeEditor.tsx:126-129`、`Preview.tsx:142-145`、`documents.ts:155`）、只读格式（`OfficeEditor.tsx:150-152`、`Preview.tsx:232`、`documents.ts:148`）、大文件暂停自动保存（`OfficeEditor.tsx:125`）、排版失败回退文本（`Preview.tsx:231`）、错误映射（`documents.ts:147-156`）

P1 正在改这些文件，行号会漂移；`capability-check.mjs` 将漂移记为 warning、文案缺失记为 error（`--strict-lines` 可升级为 error）。

## 4 性能基线（`generated/performance-baseline.json`）

方法：`scripts/office-p0/bench-office.mjs --iterations 5`。起本地 `harness --desktop`（临时 HOME 与项目副本），每个样本 5 轮独立复制后测 `open → preview → edit → save → close → reopen → text`；
耗时只含单个 HTTP 请求，不含进程启动；中位数为热态，首次冷启动（LibreOffice/Node 首次调用、临时目录）单列 `first_iteration`。本机：macOS 27.3 / Apple M4 / Node v24.12.0 / LibreOffice 26.8.3.1。
**单位 ms，中位数；无桌面 UI 参与，非真实用户输入延迟。**

| 样本 | open | 首帧 slides | 首帧 PDF（冷→热） | 首帧 text | edit | save | reopen | 编辑重开后仍存在 |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| baseline PPTX | 8.4 | 92.6 | 1121.4 → 1.1（PDF 缓存） | 3.8 | 19.9（set_shape_text） | 17.2 | 4.1 | 是 |
| baseline XLSX | 6.2 | - | 1.3 → 1.4（默认即 table 文本） | 1.3 | 14.5（set_cell） | 14.9 | 2.0 | 是 |
| baseline DOCX | 9.4 | - | 1098.4 → 1.7 | 19.0 | 36.3（insert_paragraph） | 17.9 | 3.1 | 是 |
| blank PPTX | 5.5 | 69.2 | 1032.5 → 0.4 | 1.1 | - | 5.6 | 0.6 | - |
| blank XLSX | 4.4 | - | 0.7 → 0.7 | 0.6 | - | 4.9 | 0.7 | - |
| blank DOCX | 5.0 | - | 1167.8 → 0.3 | 0.5 | - | 5.2 | 0.6 | - |
| edge PPTX complex | 5.2 | 72.2 | 1113.2 → 0.5 | 1.3 | - | 5.8 | 1.0 | - |
| edge XLSX protected | 5.5 | - | 0.9 → 0.9 | 0.8 | - | 5.3 | 1.3 | - |
| edge DOCX hyperlink | 5.2 | - | 1059.5 → 0.4 | 0.6 | - | 4.8 | 0.8 | - |

结论：冷启动瓶颈是 LibreOffice PDF 首次转换（约 1.0–1.2 s，随后缓存 ~1 ms）与 GenOffice slides 预览（~70–95 ms，每次新起 Node）；Rust 打开/编辑/保存/重开均在 5–36 ms。
基线三份经 set_shape_text / set_cell / insert_paragraph 修改并保存后重开，改动均持久化（`edit_persisted_after_reopen: true`）。完整 5 轮原始样本见 JSON。

## 5 构建与依赖清单摘要（`generated/build-and-dependencies.json`）

- GenOffice：固定提交 `690a9710a6edd97536476c8cb89598fdbc6caa80`；`genoffice.cjs`（1,702,071 B）banner 提交与 pin 一致，sha256 `d799c8c2…`；`genoffice.NOTICE` sha256 `63c439fb…`；`slides.cjs` sha256 `9338b646…`。导出 9 项（expandDeckLayout/parseDeckSpec/buildDeckPptx/auditDeck/auditSlideFindings/openPptx/savePptx/runTxn/buildRenderSlide）。
- 分通道：`slides` 有 GenOffice bundle（`tools/pptx/build.mjs` → kit）；`sheets`、`docs` **无单独 GenOffice 构建**，走 Python/Node kit（`verify.py`、`xlsx_helpers.py`/`docx_helpers.py` + openpyxl/exceljs/python-docx/docx + LibreOffice），状态如实标为 `python_node_kit_no_genoffice_bundle`。
- 依赖锁：`tools/pptx/package-lock.json`（lockfile v3，55 包）与 `~/.harness/office/node/package-lock.json`（v3，205 包）全部 `resolved` 指向 `https://registry.npmjs.org/`，无私有/git 源；许可分布：slides 锁 MIT 51、ISC 1、Unlicense 1、`(MIT OR GPL-3.0-or-later)` 1（jszip 3.10.1）、`(MIT AND Zlib)` 1（pako 1.0.11）。
- 受管运行时：`~/.harness/office` venv Python 3.12.12：python-docx 1.2.0(MIT)、python-pptx 1.0.2(MIT)、openpyxl 3.1.5(MIT)、reportlab 5.2.0(BSD)、pypdf 7.4.2(BSD-3-Clause)、pdfplumber 0.11.11(MIT)、lxml 6.2.1(BSD-3-Clause)、Pillow 13.0.0(MIT-CMU)、matplotlib 3.11.2(PSF)；Node：pptxgenjs 4.0.1、docx 9.21.0、exceljs 4.4.0（均 MIT）。系统：Node 24.12.0、soffice 26.8.3.1、pdftoppm 26.12.0。
- 离线：bundle 通过 `include_str!` 嵌入二进制，`preview_slides` 写临时目录本地运行 Node，无在线运行时依赖；未引入任何私有 npm 或新依赖。P0 未运行 `npm install` 或联网安装。
- 未复现：仓库无本地 GenOffice checkout，`tools/pptx/build.mjs` 需干净提交 + 上游 node_modules，本轮**未重新构建** bundle/NOTICE，仅按摘要固定。

## 6 未验证项（不得据此声称已通过）

1. 真实 Microsoft PowerPoint / Excel / Word 打开与排版结果。
2. LibreOffice 视觉保真（字体替换、中文换行）——只验证了 PDF 生成成功与字节数，未逐页比对。
3. GenOffice bundle 从 pin 重建（无本地 checkout）。
4. Node 写入后端（P1 受限 `set_text`）经 web/agent ops 的端到端路径与候选/提交/撤销（P1 仍在实现）。
5. P1 `txn/prepare/commit/reject/undo/backend` 路由与选区协议：未调用；仅确认 `/documents/inspect` 与 `/{doc}/inspect` 返回 200 及能力表。
6. 桌面 Electron 端到端交互与新截图：P0 未启动桌面，未新拍截图（`docs/office-p0/screenshots/README.md`）。
7. `harness office verify` 对全部样本：未逐份运行（CLI 参数顺序限 `verify <file> [--no-recalc] [--no-render]`）。
8. 编辑后经 LibreOffice 重算公式结果（67→69→67 属 P3）。
9. 32 MiB / 50000 块上限附近的大文件行为。

## 7 已知限制与遗留

- `harness office verify` CLI：`manage()` 用 `args.get(1)` 取文件，flags 放在文件前会失败；正确 `harness office verify <file> [--no-recalc] [--no-render]`（`crates/core/src/tools/office_author/mod.rs:669-674`，P0 不改 Rust）。
- 默认 `files/content` 对非 ZIP 的 `.pptx/.docx` 仍返回 200 PDF（LibreOffice 尽力），与 `/documents` 400 不一致；`missing-content-types.pptx`、`missing-workbook.xlsx` 未被会话校验拒绝。
- 受保护工作表：块级 `sheet_protected` 只读，但会话级 `read_only=false`；写入时才返回 `read_only`。
- 公式无求值：编辑后清缓存并设 `fullCalcOnLoad=1`，重开文本显示 `=SUM(...) (no cached value)`；日期 1900/1904 未换算。
- `date1904.xlsx`、`corrupt-part.docx` 等边缘行为可能随 P1/P4 改变，manifest 中 `expected.observed` 仅代表本次探测（10:25 二进制）。
- P1 并行改动正在重写 `crates/workspace/src/documents/*`、`apps/web/src/workspace/{OfficeEditor,Preview,documents}` 与 SDK；P0 未触碰这些文件，能力表里的行号与描述以 10:25 工作树为准，后续可能漂移（`capability-check.mjs` 会提示）。
- P0 假设：P1 的 `documents/inspect` 返回 `capabilities.allowed_ops/unsupported_ops` 与 `read_only_reason`（已在 10:25 构建中确认存在）；P1 的 `prepare/commit/txn` 细节不在 P0 范围内。
- 性能基线仅本机、5 次、HTTP 层；未测真实按键到首帧、输入法组合、画布拖拽、保存大文件。冷启动 PDF ~1.1 s 是 LibreOffice 首次调用，非稳态成本。
- `docs/office-p0/screenshots/` 无 P0 新截图。

## 8 重跑命令

```sh
# 0) 如 Rust 源在 P1 后变化，先重建被测二进制（P0 未改 Rust）
cargo build -p harness

# 1) 重新生成确定性样本（不触碰 baseline/ 与 supplemental/），再重算样本清单
/Users/guang/.harness/office/venv/bin/python scripts/office-p0/generate_fixtures.py
node scripts/office-p0/build-fixtures-manifest.mjs

# 2) 重新生成构建/依赖清单（读本地文件，无联网）
node scripts/office-p0/build-manifest.mjs

# 3) 探测 28 个样本在当前二进制下的真实行为、跑性能基线
node scripts/office-p0/probe-behavior.mjs
node scripts/office-p0/bench-office.mjs --iterations 5

# 4) 校验能力表（JSON schema + UI 文案 + 源码引用）
node scripts/office-p0/capability-check.mjs

# 5) 全量 P0 校验（离线）与只读测试（仅本文件，不跑桌面/全量）
node scripts/office-p0/verify.mjs
node --test tests/office-p0.test.mjs
```

## 9 P0 交付清单（本阶段新增，均未提交 git）

- `tests/fixtures/office-p0/`：`baseline/` 3、`supplemental/` 1、`blank/` 6、`edge/` 9、`invalid/` 9、`manifest.json`
- `scripts/office-p0/`：`generate_fixtures.py`、`build-fixtures-manifest.mjs`、`build-manifest.mjs`、`probe-behavior.mjs`、`bench-office.mjs`、`capability-check.mjs`、`verify.mjs`、`README.md`
- `docs/office-p0/`：`README.md`、`acceptance.md`（本文）、`capabilities.json`、`capabilities.zh-CN.md`、`screenshots/README.md`、`generated/{build-and-dependencies,fixture-behavior,performance-baseline}.json`
- `tests/office-p0.test.mjs`
- 未修改任何既有文件（无 `apps/web`、无 Rust、无 SDK、无 P1 文件）
