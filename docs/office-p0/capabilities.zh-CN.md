# Office 能力表与只读/降级原因（P0 现状）

机器可读版本：`docs/office-p0/capabilities.json`（由 `node scripts/office-p0/capability-check.mjs` 校验）。
记录时间 2026-12-30，对象是 `codex/harness-refactor` 工作树（含未提交 Office 改动，target/debug/harness 于 10:25 重新构建）。
P1 文档事务/选区正在并行实现；本表按**当前可运行构建**核对，P1 新增的 inspect 路由已在本次探测中存在。

## 1 状态图例

| 状态 | 含义 |
|---|---|
| implemented | 当前工作树已存在，且 P0 通过构建后的二进制或源码核对 |
| partial | 已存在但有明确限制（见限制列） |
| not_supported | 明确拒绝或不存在 |
| not_evaluated | P0 未验证，不声称可用 |

## 2 共用限制

| 项 | 值 | 来源 |
|---|---|---|
| 文件大小上限 | 32 MiB | `crates/workspace/src/documents/mod.rs:428-430` |
| 单次 replace_office_blocks 编辑数 | 2000 | `crates/workspace/src/documents/office.rs:359` |
| 单条编辑文本 | 1 MB | `crates/workspace/src/documents/office.rs:367` |
| XML 预算 | 16 MiB | `crates/workspace/src/documents/office.rs:7` |
| 块上限 | 50000 | `crates/workspace/src/documents/office.rs:437` |
| 幻灯片画布预览 | ≤150 页、输出 ≤24 MiB、单图 ≤8 MiB | `crates/core/src/tools/office_author/kit/harness_office/slides.cjs:75,82,79` |
| 画布预览子进程 | Node 堆 384 MB、超时 20 s、并发 2 | `crates/core/src/tools/office_author/runtime.rs:663,666,652` |
| 前端自动保存暂停阈值 | 8 MiB | `apps/web/src/workspace/documents.ts:23` |
| 可写扩展名 | docx/xlsx/pptx | `crates/workspace/src/documents/mod.rs:63-83` |
| 只读预览扩展名 | docm/xlsm/pptm/odt/ods/odp → `{ext} 仅支持只读预览`，P1 能力表 code=`unsupported_format` | 同上 + `crates/workspace/src/documents/capabilities.rs:141-153` |

写入后端：**rust**（进程内 OOXML 编辑，默认）。P1 `capabilities.rs` 另声明受限 **node**（GenOffice）后端，
当前仅 PPTX 允许 `set_text`，XLSX/DOCX 返回“受限 Node 引擎尚未接入”。P0 未端到端验证 Node 写回。

P1 inspect 路由（本次探测已存在）：`GET /documents/inspect?path=` 与 `POST /documents/{doc}/inspect` 返回
`{doc_id,path,format,backend,view_revision,disk_revision,capabilities{allowed_ops,unsupported_ops},read_only,read_only_reason,engine,pending,history,can_undo,can_redo}`。
基线实际 `allowed_ops`：
- pptx(rust)：set_text、set_shape_bounds、replace_office_blocks
- xlsx(rust)：set_cell、set_formula、replace_office_blocks
- docx(rust)：insert_paragraph、delete_paragraph、set_paragraph_style、set_run_format、set_table_cell、replace_office_blocks

## 3 PPTX（PowerPoint）

| 能力 | 状态 | 后端/入口 | 限制 |
|---|---|---|---|
| inspect | implemented | rust；`GET /documents?path=` 返回 slide/shape/shape_id/bounds_emu；inspect 返回能力表 | 块是形状内文本段落，无文本形状不产生块；只有顶层 `p:sp`（spTree 直属）暴露 bounds_emu（`crates/workspace/src/documents/office.rs:319-334`） |
| read | implemented | rust + LibreOffice；`files/content&mode=text`（`x-office-mode: text`）或 `mode=slides` JSON | 默认 `files/content` 先尝试 LibreOffice PDF，失败才回退文本 |
| preview | partial | GenOffice Node bundle（`slides.cjs preview`）+ LibreOffice PDF | ≤150 页/24 MiB/8 MiB；复杂页 `complex=true` 走兼容文本视图；多 run/换行/域/超链接/项目符号/对齐差异标记 `protectedText`（`slides.cjs:38-53`）不能画布编辑；SVG+近似字体度量，不是打印校样 |
| edit | partial | rust；`set_shape_text`、`set_shape_bounds`、`replace_office_blocks` | 拒绝混合格式 run、换行、超链接、缺 txBody、非唯一形状（`office_ops.rs:1653-1698`）；移动缩放拒绝组合/锁定/继承布局（`office_ops.rs:1579-1583`）；画布撤销仅会话内 |
| writeback | partial | rust；`POST /documents/{doc}/save`，版本校验，冲突 409 | 只重写涉及的 OOXML 部件；LibreOffice 产物不回写 |
| audit | partial | GenOffice `auditDeck/auditSlideFindings` + Python `verify.py`；画布 findings（overlap/off_slide/out_of_bounds/text_overflow*） | 启发式提醒，画布只显示计数与文案；尚无版本绑定/新增与原有问题区分 |

未支持：多 run 富文本画布编辑（用兼容文本列表 + 外部应用）；图表/表格/SmartArt/媒体结构编辑；
Node `runTxn` 写回未接入 DocumentStore（P2）；组合/锁定/继承布局移动缩放；P1 选区 AI 操作。
只读原因：`unsupported_format`（pptm/odp 等）、`lease_conflict`（另一窗口持有租约）、`too_large`（>32 MiB）。
主要 UI 文案：`Slides.tsx:257`“此页含复杂对象，使用兼容视图。”、`:120`“画布暂不可用，已切换到兼容模式”、
`:267`“复杂文本保留原始排版，请用外部应用修改文字”；`OfficeEditor.tsx` `:464/:615`“兼容文本 / 缺少形状标识，使用兼容文本编辑”、
`:608`“只列出包含文本的形状”、`:607`附近“没有包含文本的形状”、`:126-127`租约只读条、`:151`只读格式提示。

## 4 XLSX（Excel）

| 能力 | 状态 | 后端/入口 | 限制 |
|---|---|---|---|
| inspect | implemented | rust；`GET /documents?path=` 每格一块（sheet/sheet_index/cell/formula/sheet_protected） | 空表产生一个骨架块（editable=false、label 空）；公式格显示表达式，不单列缓存值 |
| read | implemented | rust 文本导出（`x-office-mode: table`，`## Sheet: 名称` 表格）+ LibreOffice 回退 | 布尔 TRUE、错误 #N/A、日期为原始序列号（未做 1900/1904 换算）；缺失共享字符串显示 `[shared string #N]`；空表只有标题+(empty) |
| preview | partial | LibreOffice PDF | 不重算，仅缓存值 |
| edit | partial | rust；`set_cell`（string/number/bool）、`set_formula`、`replace_office_blocks` | 受保护表 `read_only`“工作表受保护，无法编辑”（`office_ops.rs:554`）；`set_formula` 清缓存并设 fullCalcOnLoad=1，无公式引擎；shared/array/dataTable 公式不能覆盖（`office_ops.rs:921`）；前端网格是 40×12 移动窗口（`OfficeEditor.tsx:283`） |
| writeback | partial | rust；`save` | 保存不重算 |
| audit | partial | Python `verify.py`（openpyxl + LibreOffice recalc） | CLI 参数顺序：`harness office verify <file> [--no-recalc]`，flags 在文件前会被拒（manage() 读 args.get(1)） |

未支持：Harness 内公式求值；受保护表编辑；shared/array/dataTable 公式覆盖；行列增删/合并/样式/冻结窗格；日期序列换算；Node xlsx-gateway（P3）。
只读原因：`read_only`（sheetProtection→“工作表受保护，无法编辑”）、`unsupported_format`（xlsm/ods）、`lease_conflict`。
主要 UI 文案：`OfficeEditor.tsx:332`“只读”（锁定的公式栏）、`:352`“公式由 Excel 打开时重算”、
`Preview.tsx:231`“电子表格预览”、`documents.ts:156`“只读：文档或工作表不可修改”。

## 5 DOCX（Word）

| 能力 | 状态 | 后端/入口 | 限制 |
|---|---|---|---|
| inspect | implemented | rust；`GET /documents?path=` 每顶层 w:p 一块，block_id（w14:paraId 或 sha 内容哈希+序号），style、b/i/u/color、table_ref、editable | 只取不在嵌套 p 内的 p；sdt 内容通过后代遍历；超链接/分页/域段落可能 editable=false（如 hyperlink-and-breaks.docx 6 块中 2 块只读）；重复段落 block_id 加 `-2` 后缀 |
| read | implemented | rust + LibreOffice；`mode=text`（`x-office-mode: text`） | 读取不依赖 styles.xml；styles.xml 损坏仍可打开 |
| preview | partial | LibreOffice PDF | 白纸编辑视图不等于打印校样；PDF 是唯一视觉校样 |
| edit | partial | rust；insert_paragraph、delete_paragraph(delete_block)、set_paragraph_style、set_run_format(b/i/u/color)、set_table_cell、replace_office_blocks | run 格式作用于整段所有 run；无表格行列增删合并；不能删最后一段或含 sectPr 段落；未知容器报“不支持在该结构中编辑段落”；批注/域/脚注/图片/修订不支持 |
| writeback | partial | rust；`save` | 只重写 word/document.xml，其余部件保留 |
| audit | partial | Python `verify.py`（python-docx） | P0 未对每个 docx 样本运行 verify |

未支持：按 run 选区富文本；表格结构编辑；批注/修订/域/脚注/图片；交互分页；Node docx-engine（P4）；全局撤销（删除段落 confirm 提示“此操作无法在界面中撤销”）。
只读原因：`unsupported_format`（docm/odt）、`read_only_block`（超链接/分页/域段落 editable=false）、`lease_conflict`。
主要 UI 文案：`OfficeEditor.tsx:453`“没有可编辑的段落”、`:452`“正在编辑表格单元格”、`:398`“确定删除当前段落？此操作无法在界面中撤销。”、
`documents.ts:887-888`“文档为只读，请先接管编辑权”。

## 6 归为“降级/只读”的界面文案位置（完整清单见 JSON `ui_copy`）

- 租约只读：`OfficeEditor.tsx:126-129`、`Preview.tsx:142-145`、`documents.ts:155`（“文档正由另一个窗口编辑（只读）”，带“接管”）
- 只读格式：`OfficeEditor.tsx:150-152`、`Preview.tsx:232`、`documents.ts:148`（docm/xlsm/pptm/odt 等）
- 大文件暂停自动保存：`OfficeEditor.tsx:125`、`Preview.tsx:141`
- 排版失败回退文本：`Preview.tsx:231`、`Slides.tsx:120`
- 复杂对象/复杂文本：`Slides.tsx:257,267`
- 兼容文本编辑器（PptxEditor / Docx 无 block_id）：`OfficeEditor.tsx:464,608,615,601`

P0 未改这些文件（属 P1 并行改动范围）。`capability-check.mjs` 会校验文案仍存在且行号一致（行号漂移为 warning，文本缺失为 error）。
