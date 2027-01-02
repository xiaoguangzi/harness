# Harness Office 第二阶段 P3（C Excel）说明

本目录只追加 P3 说明；P0 基线结论（`docs/office-p0/`，含 `acceptance.md` 与 `generated/` 清单）保持不变。

## 范围与实现位置

| 项 | 实现位置 | 状态 | 说明 / 未验证 |
| --- | --- | --- | --- |
| 受控 xlsx-gateway 接入（离线固定 bundle） | `tools/xlsx/`（`package.json`、`build.mjs`）、`crates/core/src/tools/office_author/kit/harness_office/xlsx_gateway.cjs`、`xlsx_gateway.NOTICE` | 已实现 | 从 GenOffice 固定提交 `690a9710a6edd97536476c8cb89598fdbc6caa80` 打包 `xlsx-gateway` 子集；构建期依赖 `esbuild 0.28.2`、`jszip 3.10.1`、`numfmt 3.2.6`、`zod 4.6.7`（npm registry，`tools/xlsx/package-lock.json` 固定）。运行时**不从 npm 拉取**，子进程只加载仓库内嵌入的 bundle |
| 受限 Node 子进程（xlsx.cjs） | `crates/core/src/tools/office_author/kit/harness_office/xlsx.cjs`、`crates/core/src/tools/office_author/runtime.rs`（`apply_xlsx_txn`/`load_xlsx_view`/`inspect_xlsx`、`validate_xlsx_action`） | 已实现 | 子进程仅接收字节 + 白名单 JSON 动作（`action/sheet/edits/refreshFormulaValues`），`env_clear`、固定临时目录、超时 20s、输出上限 16MiB/32MiB、输入上限 32MiB、每批 ≤2000 编辑、每格文本 ≤32767、公式 ≤8192；不接收路径/脚本/网络参数 |
| read/inspect、applyCellEdits 候选、`assertOnlyTouchedEntriesChanged` + 独立允许变化清单 | `xlsx.cjs`（`loadWorkbook`/`inspect`/`applyEdits`/`allowedEntries`）、`crates/workspace/src/documents/xlsx_validate.rs` | 已实现 | Rust 重新打开 base/candidate 两个 ZIP，逐条目比对摘要并**独立**推导允许清单（不信任引擎的 `touchedEntries`）：目标 sheet part、`xl/sharedStrings.xml`（有写入）、`xl/workbook.xml`（写公式时）、`xl/styles.xml`（样式编辑；缺失则新增并允许 `[Content_Types].xml`/`xl/_rels/workbook.xml.rels`）、`xl/calcChain.xml` 删除及关联的 content-types/rels（仅当 base 有 calcChain 且写公式，对应 gateway 删除陈旧 calcChain）；其余任何部件变化 → 整批拒绝。未选中单元格内容/公式必须不变，新增未选中单元格也拒绝；目标单元格必须按请求落盘 |
| LibreOffice 仅校样，不能写回原件 | （沿用 P0/P2 约束） | 保持 | P3 不新增任何 LibreOffice 写回路径 |
| 公式结果可信状态与依赖失效 | `xlsx.cjs`（`evaluateCell`/`evaluateWorkbook`/`applyEdits`）、`txn.rs`（`formulas` 元数据）、`apps/web/src/workspace/xlsxModel.ts`/`univerXlsx.ts` | 已实现 | 状态语义见下节。编辑后对受影响公式（被编辑格出现在其引用/范围中，跨表引用保守视为受影响）重新试算，并通过 gateway `formulaValues` 写回缓存 `<v>`；不理解的公式一律 `pending`，不会伪装成确定结果 |
| SUM/IF/百分比/跨表/错误传播 | `xlsx.cjs` 自研轻量求值器 | 已实现 | 支持数字/字符串/布尔/比较/算术/`^`/`%`/`&`、单元格与区域、`Sheet!A1`、带引号 sheet、`$`、SUM/AVERAGE/MIN/MAX/COUNT/COUNTA/IF/IFERROR/ROUND/ROUNDUP/ROUNDDOWN/INT/ABS/MOD/POWER/SQRT/LEN/LEFT/RIGHT/MID/CONCAT/CONCATENATE/AND/OR/NOT/ISBLANK/ISERROR/ISNUMBER/ISTEXT/ERROR.TYPE；命名范围仅在指向单元格/区域时解析；数组公式/共享公式从属格/模拟运算表/未知函数 → `pending`；除零等 → `error` 并传播 |
| 1900/1904 日期、手动计算、动态数组、命名范围/外链降级 | `xlsx.cjs`（`dateText` 走 gateway `serialDateText`，`calcMode`/`fullCalcOnLoad`/`date1904` 读自 workbook.xml）、`univerXlsx.ts`、`XlsxWorkbench.tsx` | 已实现（降级明确） | 1904 日期系统由 workbookPr 读取并用于日期显示；手动计算/`fullCalcOnLoad` 在 UI 状态栏标注，不静默把缓存当可信；动态数组/数组公式/共享公式拒绝写入并显示为待重算/只读；命名范围非区域引用 → `pending`；外链公式引用外部工作簿 → `pending`（不解析外链，也不写回外链） |
| 工作簿模型与区域事务 | `apps/web/src/workspace/xlsxModel.ts`、`crates/workspace/src/documents/txn.rs`（`ApplyCells`、`xlsx_action_for`、`check_xlsx_scope`）、`mod.rs`（`CellEdit`/`CellStyle`） | 已实现 | 多选/拖选（Univer 或表格兜底）、矩形 TSV 粘贴、区域清除、向下填充（公式按相对引用平移，绝对 `$` 不变）、样式变更（`writeValue=false`，保留内容；`styleReset` 清格式）；整批一个可撤销事务。A1 展示坐标与 0-based 仅在 `xlsx_action_for`（Rust→引擎）与 `univerXlsx.ts`（Univer→A1）两处做一次转换。空值/空字符串/数字文本/前导零 `00123`（保持文本类型）/布尔/日期类型保持；日期通过数字格式与日期系统显示 |
| 合并/保护/共享公式/数组/外链/未加载区域全范围预检 | `xlsx.cjs` `precheck`、`xlsx_validate.rs` `validate_apply_cells`、`xlsxModel.ts` `precheckEdits`、`XlsxWorkbench.tsx` | 已实现 | 任一项命中即整批拒绝（无部分成功）：受保护 sheet（`sheetProtection`）、受保护范围相交、隐藏 sheet、合并区域非锚点/内部含内容、共享公式（主格/从属格）、数组公式、模拟运算表、超过加载上限（`truncated`/未加载区域）、同批重复写入、跨 sheet 单批（Rust 层直接拒绝） |
| 同会话单写入后端 | `capabilities.rs`、`txn.rs`、`runtime.rs` | 已实现 | XLSX Rust 后端开放 `set_cell/set_formula/replace_office_blocks`（沿用旧行为，旧测试不回归）；受限 Node 后端开放 `set_cell/set_formula/apply_cells`，明确拒绝 `replace_office_blocks` 与其他动作；后端切换仅在未修改时允许（P1 语义）。UI 与 Agent 共用 capability，未支持动作明确拒绝，不静默切换 |
| 前端 Univer 网格（开源） | `apps/web/src/workspace/UniverGrid.tsx`、`univerXlsx.ts`、`XlsxWorkbench.tsx`、`OfficeEditor.tsx` | 已实现（只读对照 + 编辑） | 依赖 `@univerjs/presets@1.7.0` + `@univerjs/preset-sheets-core@1.7.0`（Apache-2.0，pnpm 安装，`pnpm-lock.yaml` 已更新）。映射：工作表身份（`sheet-<sheetId>`）、行高列宽/隐藏、冻结、合并、字体/边框/背景色、数字/日期/百分比格式、公式（`f` 原公式 + `v` 结果）与缓存、保护范围（UI 只读并提示）。未加载区域明确提示，禁止写回。加载路径单向（服务端→Univer），`ready` 翻转前忽略命令，`captureEdits` 只对比投影与实时快照且忽略 Univer 对同公式的重算，避免回写循环；提交/拒绝后按新 revision 重建工作簿。Univer 挂载失败或环境不支持（无 2D canvas/ResizeObserver）时回退到可编辑兜底表格网格（保留 `.xlsx-editor` 等旧类） |
| 选区进入对话输入框 | `apps/web/src/workspace/state.ts`（`useXlsxSelection`）、`XlsxWorkbench.tsx`、`apps/web/src/main.tsx` | 已实现 | 复用 P1 选区协议（`canSendSelectionToAi` IME 门控；sheet+range+revision；预览最多 6×8 格）；只写入对话输入框的引用标签/可移除 chip，**不自动发送** |
| 保存与验收 | `crates/workspace/src/documents/txn.rs`（`undo_last_change`）、`crates/server/src/web/workspace.rs`（`GET /documents/xlsx-view`、`POST /documents/{doc}/undo-last`）、`documents.ts`（`refreshXlsxView`/`applyCellBatch`/`undoLastChange`）、`apps/desktop/main/proxyRules.ts` | 已实现，**未运行测试** | 预览/编辑走 P1 `prepare → commit`（候选差异、旧 base_revision 拒绝、并发手改保留、草稿恢复、撤销、保存重开）。见下方“尚未执行的验证” |

## 公式状态语义

| 状态 | 含义 | 单元格显示 | 公式栏 |
| --- | --- | --- | --- |
| `trusted`（可信缓存） | Harness 求值结果与文件缓存 `<v>` 一致 | 结果 | 原公式 + “可信缓存” |
| `interactive`（交互试算） | Harness 求值成功，文件未缓存或缓存不一致（`staleCache` 标记） | 结果 | 原公式 + “交互试算” |
| `pending`（待重算） | 求值器不支持（未知函数、数组/共享从属/模拟运算表、非区域命名范围、外链、超长公式等） | 已有缓存或留空，**不伪装为确定值** | 原公式 + “待重算（原因）” |
| `error`（错误） | 除零、无效引用、错误传播（`#DIV/0!`、`#VALUE!`、`#REF!`、`#NAME?`、`#NUM!`、`#N/A` 等） | 错误码 | 原公式 + “错误” |

编辑后：受影响的公式（引用被编辑单元格或范围，跨表引用保守处理）重新试算并通过 gateway `formulaValues` 写入缓存，其余 sheet 保持字节不变；未理解公式仅给出 `pending`。失败批次不产生任何字节变化，候选与预览保持不变。

## 青禾试点.xlsx 67 → 69 → 67 设计证据

- 基线 `tests/fixtures/office-p0/baseline/青禾试点.xlsx`（sha256 `eccabe92…de610`）：Sheet1 `到馆记录` 的 B2=38、C2=29、D2=`<f>SUM(B2:C2)</f><v></v>`（缓存为空，因此初始状态为 `interactive`，结果 67）。
- B2 改为 40：`applyEdits` 经 `applyCellEditsToXlsx` 写回，重新求值 D2=69，再以 `formulaValues` 把 D2 缓存写为 69；`loadWorkbook` 读回 B2=40、D2.cached=69；允许变化清单仅包含目标 sheet（及必要时的 styles/workbook），没有其他部件。
- 撤销：`undo_last_change` 恢复上一版本字节（或重新应用 B2=38），D2 求值 67，缓存写回 67，读回 B2=38、D2.cached=67。
- 说明：以上是设计路径与上文探针（非测试）证据；完整端到端（HTTP/UI/LibreOffice 校样）未在本次执行。

## 命令（本次未运行，按用户要求停止测试执行）

```sh
node --test tests/office-p3.test.mjs
node --test tests/documents.test.mjs
node --test tests/office-rich-edit.test.mjs
node --test tests/office-p0.test.mjs
cargo test -p harness-workspace documents::
cargo check --workspace --tests
pnpm --filter @harness/web exec tsc --noEmit
pnpm --filter @harness/web build
node tools/xlsx/build.mjs /private/tmp/harness-genoffice-7134
```

本次实际执行的只有编译级检查（非测试）：`cargo check --workspace --tests`（通过，仅剩与 P3 无关的既有 `unused_mut` 告警）、`pnpm --filter @harness/web exec tsc --noEmit`（通过）、`node --check crates/core/src/tools/office_author/kit/harness_office/xlsx.cjs`（通过）。

## 已知限制与未验证项

- **未运行任何测试**（`cargo test`、`node --test`、verify/capability-check/bench、桌面/浏览器测试均未执行，按用户最新指示停止）；`tests/office-p3.test.mjs` 与 `crates/workspace/src/documents/p3_excel_tests.rs` 为新增用例代码，尚未运行验证。
- **未用真实 Microsoft Excel 验证**打开/重算/保存；所有结论来自 OOXML/gateway 行为与设计，不声称已通过真实 Excel 验证。
- Univer 网格在 Vite/Electron 实际浏览器中的挂载、worker/CSS 加载、只在只读/编辑模式间的切换未在本次运行验证（tsc 类型检查通过；无 workerURL，公式求值由服务端负责，Univer 内置工具栏/菜单隐藏）。
- LibreOffice 校样路径本次未运行。
- 动态数组（`FILTER`/`XLOOKUP` 等）不支持，显示为待重算并按数组公式拒绝写入；共享公式整组拒绝写入；外链工作簿不解析、不写回；1900 闰年 2 月 29 日序列边界沿用 gateway `serialDateText`，未额外验证。
- 样式映射覆盖字体粗斜下划线删除线、字号、字体色/填充色、数字格式、水平对齐、四边边框；垂直对齐/换行/缩进/条件格式/数据有效性/批注/图片/图表/表格对象未映射（Univer 侧忽略，服务端不修改）。
- 单批 `apply_cells` 仅支持一个工作表；跨表一次批量被明确拒绝（需拆成多个事务）。
- `tools/xlsx/node_modules` 为构建期依赖（已在仓库本地安装、不入 Git 追踪由项目约定决定）；`xlsx_gateway.cjs` 已嵌入 Rust kit，运行时不需要该 node_modules。
- 旧 Rust XLSX 路径（`set_cell/set_formula/replace_office_blocks`）保持原行为供旧测试与兜底使用；Node 会话中 `apply_cells` 通过同一会话锁、选区和校验管线。
- `docs/office-p0/` 基线文件未改动；`genoffice.NOTICE` 与被 pin 的 `genoffice.cjs` 未改动（`genoffice.NOTICE` sha256 `63c439fb…ad22b` 保持不变）。
