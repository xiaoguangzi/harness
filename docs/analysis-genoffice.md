# GenOffice / 千问办公 调研与 Harness 文档编辑路线可行性分析

- 日期：2026-12-28
- 范围：本仓库 `codex/harness-refactor` 工作树（含未提交改动）；只读调研，不修改任何代码。
- 方法：联网检索 + 抓取公开仓库/官方文档/发布 API；结合仓库内代码与 `docs/plan-document-session.md` 核实 Harness 现状。
- 声明：外部信息以 2026-12-28 检索结果为准，标注“未验证”的条目表示未找到可核验的一手来源。

---

## 1. 结论摘要

1. **“genoffice”指 Genspark 开源的 GenOffice**（`genspark-ai/genoffice`），不是阿里的项目。Apache-2.0（`ee/` 目录除外，为 GenOffice Enterprise License），TypeScript 为主 + Rust xlsx sidecar；Electron 七个应用（Docs/Sheets/Slides/PDF/Markdown/HTML/Shell），自带 CLI 与 MCP。GitHub 创建于 2026-07-31，最新 release `v0.15.893`（2026-12-26），截至 2026-12-28 约 16,090 stars、2,139 forks。核心思路是“原始文件为唯一事实来源 + 块树/字节锚点 + 只改脏块、其余字节保留”：Docs 用 Tiptap/ProseMirror 块编辑器，Sheets 基于 Univer + 自研 Rust xlsx 引擎，Slides 为自研 pptx 引擎 + 画布渲染，PDF 基于 PDFium。
2. **“千问办公用 genoffice 魔改”没有任何可核验证据，倾向于误传**。千问办公 = 阿里通义团队的 QwenWork（qwenwork.cn），2026-08-03 公测，桌面/网页/钉钉三端，客户端闭源专有；其官方帮助文档描述幻灯片工作台是 **1280×720 的 HTML 画布**并导出 PPTX/PDF/HTML，和 GenOffice 的 pptx 引擎路线不同。GenOffice 只是把 Qwen 列为可 BYOK 的模型供应商之一，这不构成代码关系。两者恰好在 2026-08 上旬先后发布，媒体/社区是“并列对比”，未见“同源/魔改”的报道。**无法确认有任何代码共享**（除非解包闭源客户端做代码指纹比对，本次未做，也不建议以此作为依据）。
3. **Harness“现在的效果确实很差”的根因不在会话/保存层，而在“编辑器形态 + 文档模型 + 预览渲染”三者**：
   - 会话层（P0–P4b）其实很扎实：DocumentSession/DocumentStore、自动保存、冲突与恢复草稿、op log、文件级 lease、7 个 `doc_*` Agent 工具、写路径守卫、OOXML 语义 op（`crates/workspace/src/documents/mod.rs:148-208`、`office_ops.rs:1-5`、`crates/server/src/web/workspace.rs:122-131`、`crates/core/src/tools/documents.rs:972-978`）。
   - 但侧栏编辑器是**表单式列表**：docx 是“每段一个 textarea + 样式下拉 + 整段加粗/斜体/下划线/颜色按钮 + 表格单元格 textarea”，xlsx 是“按工作表分页的表格 + 值/公式切换”，pptx 只列出含文本的形状 textarea（`apps/web/src/workspace/OfficeEditor.tsx:330-533, 160-325, 535-642`）；不是所见即所得，不能增删幻灯片/图表/图片，也没有撤销重做（删除段落弹 `window.confirm` 且提示“无法在界面中撤销”，`OfficeEditor.tsx:383`）。
   - 预览方面：docx/pptx 走服务端 `render_office_pdf`（`crates/server/src/web/workspace.rs:228-243, 261-309`，底层是 LibreOffice 渲染）后以只读 PDF 展示，失败回退文本；xlsx 是表格视图或 PDF 排版预览（`apps/web/src/workspace/Preview.tsx:162-190, 227-242`）。所以“看”和“改”是两套割裂体验：预览还行，改起来像填表。
4. **不建议整体引入/魔改 GenOffice 作为 Harness 编辑器**。理由：整套 Electron 套件与 Harness 架构重复（AI 面板、CLI/MCP、七个 app），其 npm 包全部 `private: true` 未发布，仓库是私有树的快照镜像（`CONTRIBUTING.md`），同步成本高；品牌/商标不可沿用；整体嵌入后与 DocumentSession/Agent 协同是两套状态，且文件大小/进程开销大。**可以借鉴或 vendor 其 Apache-2.0 引擎包**（如 `@genoffice/docx-engine`、`@genoffice/pptx-engine`）作为局部渲染/块模型基础，但要自建 UI 与适配层。
5. **提升幅度（主观估计，非实测）**：整体外挂/iframe 引入 GenOffice 对“侧栏内编辑”的体验提升有限（约 1.5–2×，且交互割裂）；分格式引入成熟引擎（docx 用 Tiptap + 块引擎、xlsx 用 Univer 开源核心、pptx 用画布引擎）对对应格式可提升 4–10×，但需 2–4 个月以上投入和持续维护；先做 1–2 周的预览/交互打磨也能获得约 1.5–2× 的主观提升。
6. **推荐路线**：先做低成本打磨（预览优先 + 交互修补），再按格式逐步替换编辑器内核（xlsx→Univer 核心，docx→Tiptap/vendor docx-engine，pptx→画布），全程保留现有 DocumentSession/保存事务/冲突恢复/Agent 工具。只有产品定位转向“完整桌面 Office”时才考虑整套 GenOffice 或 ONLYOFFICE/Collabora 嵌入。

---

## 2. GenOffice / 千问办公 核实结果

### 2.1 GenOffice（已核实的事实）

| 项 | 事实 | 来源 |
|---|---|---|
| 仓库 | `https://github.com/genspark-ai/genoffice`，Genspark（Mainfunc, Inc.）组织下，公开仓库 | GitHub API / README |
| 定位 | 开源 AI Office 套件：Docs、Sheets、Slides、PDF、Markdown、HTML（仓库内还有 whiteboard/shell workspace），带内置 AI agent、`genoffice` CLI、agent skill、MCP（README 称 29 个工具） | README.zh-CN |
| 许可证 | Apache-2.0，仅 `ee/` 目录例外，采用 GenOffice Enterprise License（禁止生产使用/分发，需企业协议）；GenOffice/Genspark 名称与标识为 Mainfunc 商标，fork 需换品牌 | `LICENSE`、`ee/LICENSE`、README |
| 创建/活跃度 | 仓库创建 2026-07-31；最新 release `v0.15.893` 发布于 2026-12-26；截至 2026-12-28 stars 16,090、forks 2,139、open issues 119（会变动）；最近提交 2026-12-28 | GitHub API（`/repos/genspark-ai/genoffice`、`/releases/latest`、`/commits`） |
| 语言/技术栈 | TypeScript 约 86.5 MB、CSS 2.1 MB、Rust 约 1.68 MB（xlsx sidecar/引擎）、其余少量；Electron 桌面壳 | GitHub API `/languages`、README |
| 文档引擎 | Docs：`docx-engine` 把 `word/document.xml` 解析为块树（每块锚定原始 XML 片段），Tiptap 编辑，保存时只把脏块拼回 OOXML、其他 zip 条目逐字节复制 | `CONTRIBUTING.md`、`docs/i18n/README.zh-CN.md` |
| 表格 | Sheets 扩展 Univer（Apache-2.0）UI 内核，加自研 Rust xlsx sidecar（calamine + IronCalc），支持公式/图表/透视/切片等（README 宣称） | README、`apps/sheets/native`、`CONTRIBUTING.md` |
| 幻灯片 | 自研 `pptx-engine` / `pptx-render` / `pptx-ops`，Konva 画布渲染（README 致谢列 Konva） | `packages/` 列表、README |
| PDF/转换 | PDFium 文本与图片原位编辑；本地 `pdf2docx` / `html2docx` / `hwp2docx` 等；Markdown/HTML 编辑器 | README、`CONTRIBUTING.md` |
| 包发布状态 | monorepo 根 `package.json` 为 `"private": true`，`packages/*` 的 `package.json` 也是 `"private": true`；**未发布到 npm**（本次检查 `packages/docx-engine`、`packages/pptx-engine`） | `package.json`、`packages/*/package.json` |
| 仓库性质 | GitHub 是私有主干的“快照镜像”，`main` 以 `Sync snapshot` 单提交推进，外部 PR 由维护者导入私有树 | `CONTRIBUTING.md` |
| 离线/隐私 | 文档打开/编辑/保存/转换全本地；官方打包版默认发送有限使用统计（可关闭，不含文档内容）；AI 需 Genspark 登录或 BYOK（支持 Qwen/DeepSeek 等） | README |
| 体积 | GitHub release 中 `GenOffice-0.15.893-arm64.dmg` 约 218 MB（228,977,214 bytes） | GitHub release API |

### 2.2 千问办公（QwenWork）核实结果

| 项 | 事实 | 证据等级 |
|---|---|---|
| 产品 | 阿里通义团队/钉钉体系的 AI 原生办公平台 QwenWork（qwenwork.cn），2026-08-03 公测，覆盖 Web、桌面端（Win/Mac）、钉钉内置入口 | 官方帮助/阿里云文章 + 媒体（见参考链接） |
| 工作台 | 幻灯片工作台右侧画布是 **16:9 HTML 画布（1280×720）**，有“幻灯片/大纲/文件”三个标签，导出 PPTX/PDF/HTML | 官方帮助中心：`https://qwenwork.cn/docs/workspaces/slides`（已核实） |
| 文档/表格 | 官方与阿里云文章描述支持 Word/Excel/PPT 生成、可编辑成品交付；具体编辑器技术栈未公开 | 阿里云开发者社区文章（2026-09-19、2026-12-22） |
| 客户端 | 桌面客户端被第三方下载站与 AUR 描述为闭源专有（AUR `qwenwork-bin` 的 Licenses: custom；`qwenwork.info` 称无公开源码）。**未找到官方 GitHub 仓库或开源许可** | 第三方（低权威度），官方开源声明**未验证** |
| 与 GenOffice 关系 | **未找到任何官方或可靠来源证明千问办公基于/魔改 GenOffice**；GenOffice 只是支持把 Qwen 作为 BYOK 模型接入；两者在同一时间段发布，媒体文章是并列对比而非同源报道；官方文档对幻灯片的“HTML 画布”描述也与 GenOffice 的 pptx 引擎实现不同 | 检索结论（无证据） |

### 2.3 关系判定（三档）

- **已证实**：GenOffice 由 Genspark（Mainfunc）开源维护，Apache-2.0（`ee/` 例外）；千问办公是阿里 QwenWork，闭源商业产品（无公开源码仓库，官方许可细节未验证）；两者是不同公司的不同产品。
- **社区推测**：把“千问办公”和“GenOffice”放在一起对比的文章较多（如同期评测、收费/本地化差异），但没有任何“千问办公基于 GenOffice”的推测或爆料被检索到。
- **无法确认/未验证**：千问办公内部是否使用了与 GenOffice 相同的开源组件（如 Tiptap/Univer/PDFium）——闭源客户端无法从外部确认；本次**没有**做解包/指纹比对，因此不能下“用了/没用”的断语。综合现有证据，用户所说“千问办公用 genoffice 魔改”**大概率是误传/张冠李戴**（可能是把 GenOffice 支持 Qwen 模型、或同期发布混在一起）。

---

## 3. Harness 现状与“效果差”的根因

### 3.1 已经建成的资产（应保留）

- 文档会话层 P0–P4b 已全部落地：`docs/plan-document-session.md:100`（P0）、`:165`（P1）、`:212`（P2）、`:299`（P3）、`:355`（P4a）、`:407`（P4b）。
- `DocOpKind` 已有 10 种语义操作：`ReplaceText`、`ReplaceOfficeBlocks`、`SetCell`、`SetFormula`、`InsertParagraph`、`DeleteParagraph`、`SetParagraphStyle`、`SetRunFormat`、`SetTableCell`、`SetShapeText`（`crates/workspace/src/documents/mod.rs:148-208`）。
- OOXML 操作是“解析受影响 part → 最小 XML 拼接 → 良构校验 → zip 条目原样复制”的字节保真路径（`crates/workspace/src/documents/office_ops.rs:1-5`）。
- 文档 API / SSE / 自动保存 / 冲突恢复 / 草稿 / lease：`crates/server/src/web/workspace.rs:122-131`；前端 controller 自动保存文本 600ms、Office 1200ms（`apps/web/src/workspace/documents.ts:17-23`）。
- Agent 协同：7 个文档工具（`doc_open/doc_list/doc_read/doc_apply/doc_save/doc_save_as/doc_reload`，`crates/core/src/tools/documents.rs:972-978`）与写路径守卫（打开会话后 `office` 工具的 `run/pack` 写盘被拒，`crates/core/src/tools/office_author/mod.rs:39`）。
- 受管 Python/Node + LibreOffice verify/render（`crates/core/src/tools/office_author/mod.rs:6-10, 31-39`）。

### 3.2 实际编辑能力（“差”的直接来源）

- **DOCX**（`apps/web/src/workspace/OfficeEditor.tsx:330-533`）：段落列表，每段一个 textarea；样式是一级下拉（`Normal` 等选项）；加粗/斜体/下划线/颜色作用于段落内所有 run；表格以“表/行/列 + textarea”罗列；插入/删除段落是离散按钮；删除段落弹确认框且提示“此操作无法在界面中撤销”（`:383`）。界面顶部自己写着“段落显示稳定 block_id 与样式……表格单元格通过 set_table_cell 编辑”（`:408-410`）——这是**开发者调试式 UI**，不是文档编辑体验。
- **XLSX**（`OfficeEditor.tsx:160-325`）：按工作表分页的表格（`PAGE_SIZE` 行一页），单元格有值/公式模式切换、值类型下拉、公式解锁按钮；不是网格/公式栏/选区/拖拽填充；公式不在前端内联重算（`docs/plan-document-session.md:424`）。
- **PPTX**（`OfficeEditor.tsx:535-642`）：只列出含文本的形状（“无文本的形状不可在此编辑”，`:595`），每个形状一个 textarea，`set_shape_text` 整体替换；没有幻灯片缩略图、画布、拖拽、母版/版式、增删幻灯片。
- **预览**：docx/pptx 默认走 LibreOffice 生成 PDF（`crates/server/src/web/workspace.rs:228-243, 261-309`）后只读展示，失败回退文本视图（Streamdown 渲染抽取文本）；xlsx 是 `Workbook` 表格视图或 PDF 排版预览（`apps/web/src/workspace/Preview.tsx:162-190, 227-242`）。也就是说**看**和**改**是两个世界：预览是“论文式排版”，编辑是“表单”。
- **能力边界**（`docs/plan-document-session.md:424-426`）：`set_run_format` 仅 b/i/u/color；样式名只校验标识符；表格增删行列/合并、图片/图表、PPTX 增删/复制幻灯片均不支持；公式重算依赖外部 LibreOffice，前端不重算；无撤销重做（P4a 明确留给后续）。

### 3.3 根因判断

“效果差”不是某一个 bug，而是三层叠加，按影响排序：

1. **渲染/编辑引擎缺失（约 4 成）**：没有分页/画布的所见即所得编辑面；docx 用 textarea 逐段改、pptx 只有文本框、xlsx 无网格交互。用户看到的是“表单”而不是“文档”。
2. **文档模型与语义 op 覆盖窄（约 3 成）**：快照 `Block` 只有 text/style/bold/italic/underline/color/cell/formula/slide/shape 等少量字段（`crates/workspace/src/documents/office.rs:17-54`），没有布局/图片/表格结构/幻灯片元素模型；对应 op 无法表达富操作，所以 UI 也就只能做这些。
3. **交互设计（约 3 成）**：无撤销重做、删除不可逆、分页（`OfficeEditor` 100 条分页）、调试式 block_id 标签、保存/冲突条与编辑区分离；用户操作路径长、心理负担大。
4. **会话/保存层不是问题**：自动保存、冲突、草稿、lease、op log、Agent 协同都已经完整（见 3.1），不要为了“效果差”重写这一层。

---

## 4. 能力对比矩阵

> 说明：GenOffice 能力来自其 README/代码结构；“Harness 现状”来自仓库代码。许可信息以 2026-12-28 检索到的一手页面为准；商业条款会变动。

| 维度 | Harness 现状 | GenOffice（整套） | GenOffice 引擎包（docx/pptx-engine） | Univer | ONLYOFFICE Docs | Collabora Online / LibreOffice headless | Tiptap / ProseMirror |
|---|---|---|---|---|---|---|---|
| 许可 | 自有 | Apache-2.0（`ee/` 为企业许可）；商标不可用 | Apache-2.0（仓库内 `private`，未上 npm） | 核心 Apache-2.0；图表/透视/打印/Office 转换/协作/Server/AI SDK 需商业版（Business $99/月起、$1,000/年起） | AGPLv3 或商业授权 | Collabora Online 源码 MPL-2.0，但可执行分发包附带专有附加条件（官网 Terms）；LibreOffice 本体 MPL-2.0 | MIT |
| 架构 | Rust workspace + Electron/React | Electron 七应用 + 纯 TS 引擎 + Rust xlsx sidecar | 纯 TS 包（依赖 `jszip`、`fast-xml-parser`、`@genoffice/zip-gate` 等） | 浏览器端 Office SDK（可自托管） | 独立服务/容器 + iframe 嵌入 | 独立服务/容器 / 本地 soffice 进程 | 前端富文本编辑器框架 |
| DOCX 编辑 | 段落/表格单元格文本 + 样式 + b/i/u/color；无撤销 | 块树 + Tiptap 富编辑，分页排版，样式/批注/修订/公式往返 | 解析→块树（`docxIndex` 锚点+原始 XML 切片）+ 片段生成+字节级段落补丁 | 基础文档编辑/格式/列表/目录（开源）；图表/脚注/增强表格等在商业版 | 高保真版式编辑（Word 兼容度行业最高一档） | 与 LibreOffice 一致的高保真版式编辑 | 需自己定义 schema/渲染；无 OOXML 保真层 |
| XLSX 编辑 | 分页表格 + 值/公式切换；无网格/填充/图表；前端不重算 | Univer UI + Rust xlsx 引擎，公式/图表/透视（宣称） | 无单独 xlsx 包（Sheets 用 `xlsx-gateway`） | 开源核心：编辑/公式/格式/筛选/排序/表格；图表/透视/打印/导入导出在商业版 | 高保真表格+公式+图表 | 高保真表格+公式+图表 | 不适用 |
| PPTX 编辑 | 仅文本形状 textarea；无画布/增删页 | 自研 pptx 引擎 + Konva 画布，母版/版式/参考线/3D/录制旁白等 | `pptx-engine` + `pptx-render` + `pptx-ops` | 开源版只有基础幻灯片模型与界面；完整幻灯片/商业版 | 高保真幻灯片编辑 | 高保真幻灯片编辑 | 不适用 |
| 公式/图表/样式 | 仅 `SetFormula` 与有限 run 格式；图表/图片不支持 | 公式实时、图表、样式/主题 | 引擎层有 chart/diagram/3D 解析/生成包 | 公式开源；图表/透视商业 | 完整 | 完整 | 依赖自定义扩展 |
| 撤销/重做 | 无（删除不可撤销，见 `OfficeEditor.tsx:383`） | 有（AI 操作可回滚快照、可撤销批次） | 需自建（ProseMirror 自带 history 但 Harness 无） | 有（编辑器内） | 有 | 有 | ProseMirror history（自带） |
| 协作 | 单机 + 文件 lease/接管 | 单机为主（README 称协作需自建） | 无 | 商业版含实时协作；开源版不含 | 商业/AGPL 服务端支持多人协作 | 支持多人协作 | 需额外服务（Yjs 等） |
| 离线/本地 | 本地优先 | 本地优先（官方版有可关统计上报） | 纯本地代码 | 可离线运行（商业许可本地校验） | 需本地服务/容器 | 需本地服务/容器或 soffice | 纯前端 |
| 包体/性能 | 轻（复用系统/LibreOffice 渲染，PDF 缓存 24 份，`workspace.rs:228-243`） | 安装包约 218 MB（dmg）；Electron 多进程 | 仅引入所需 TS 包，体积中等 | 前端包体积中等偏大；大表性能需调优 | 服务端重（Java/Node + 转换服务） | 服务端重（LibreOffice/Kit 进程） | 轻 |
| 集成成本 | — | 高（整套架构重复、私有包、镜像同步、品牌） | 中高（需自建 UI + 适配 DocOp/快照） | 中（xlsx 网格 + 自建导入导出） | 高（服务部署、iframe、许可证） | 高（服务/进程、MPL/专有条件、运维） | 中（docx 需自建保真层） |
| 对 Harness 许可风险 | — | 低（Apache-2.0，但 `ee/` 不可用、商标不可用） | 低（Apache-2.0，需保留 LICENSE/NOTICE） | 中（误用商业功能会违反许可） | 高（AGPL 传染/商业授权） | 中（MPL 文件级 + 分发附加条件） | 低 |

---

## 5. 引入 GenOffice（及备选）的集成评估

### 5.1 三种接入方式与代价

**A. 把 GenOffice 作为独立应用/iframe 嵌入（`genoffice open`、CLI、MCP 或直接启动其 Electron app）**
- 优点：几乎零改造即可获得高保真 Docs/Sheets/Slides 体验；CLI/MCP 可被 Agent 调用。
- 缺点：与 Harness 是两套进程/两套状态；DocumentSession、保存事务、冲突恢复、草稿、lease、op log、7 个 `doc_*` 工具全部绕开；用户要在“Harness 侧栏”和“GenOffice 窗口”之间切换；官方版默认有使用统计（可关）；商标不可沿用，若 fork 必须换品牌；`main` 是私有树快照，上游更新难以 merge。
- 工作量：2–4 人周做拉起/窗口/文件交接；但产品体验是“外挂”，不解决侧栏内编辑差的问题。**不推荐作为主路线**。

**B. Vendor GenOffice 的 Apache-2.0 引擎包（推荐的可选局部路线）**
- `packages/docx-engine`、`pptx-engine`、`pptx-render`、`pptx-ops`、`zip-gate` 等是纯 TS、单元测试齐全的包；docx-engine 的“块树 + 原始 XML 锚点 + 只拼脏块”与 Harness 的“字节保真 OOXML”思路一致，可直接参考或引入。
- 注意耦合：`@genoffice/docx-engine` 的 `package.json` 依赖 `@genoffice/pptx-engine`、`@genoffice/zip-gate`、`@genoffice/agent-core`；所有包 `private: true`，需要从仓库 vendor 源码（git subtree/复制 + 保留 LICENSE/NOTICE），并持续手动同步上游快照。
- 需要自建：React 编辑器壳（Tiptap schema/分页渲染）、Harness 快照 `Block` 扩展、`DocOp` 扩展、op log 序列化、冲突/自动保存/lease/Agent 工具适配层。现有 `DocumentStore/DocumentSession` 仍可作为唯一事实来源，编辑器只是视图。
- 工作量：仅 docx 富编辑约 6–10 人周；加 pptx 画布约 8–12 人周；1 名前端 + 1 名 Rust 工程师估算。

**C. 只把 GenOffice 当 Agent 侧“文档作者”工具（CLI/MCP）**
- 与现有 `office_author`（受管 Python/Node + LibreOffice verify/render，`crates/core/src/tools/office_author/mod.rs:6-10`）职责重复；Harness 已有 `doc_*` 工具 + 写路径守卫。仅可借鉴其 agent skill 与 `docs compare`（redline）等命令设计，不必引入依赖。

### 5.2 与现有文档会话层的兼容/改造清单

- **保留（不动）**：`DocumentStore/DocumentSession`、auto-save 队列（`apps/web/src/workspace/documents.ts:17-23, 963+`）、冲突解决/恢复草稿、op log、文件级 lease/接管、SSE 事件、桌面代理白名单、7 个 Agent 工具与写路径守卫、zip 安全检查、`office_author` verify/render。
- **替换/增强**：
  - 快照模型：`Block` 需扩展富字段（段落 runs、表格结构、图片/图表、幻灯片形状与布局等），或引入“引擎模型 + 只读快照投影”的适配层（`crates/workspace/src/documents/office.rs:17-54` 当前字段很窄）。
  - 操作集：`DocOpKind` 需增加表格行列/合并、图片/图表、幻灯片增删/移动、run 级样式等（`mod.rs:148-208` 目前 10 种）；撤销重做可客户端重放或服务端 checkpoint（P4b 已有入口：`docs/plan-document-session.md:405, 424-426`）。
  - 前端 UI：`OfficeEditor.tsx` 从表单替换为分格式编辑器（docx：Tiptap；xlsx：Univer 核心网格；pptx：画布）；`Preview.tsx` 的 PDF 排版预览可保留并增强（缩略图/翻页/缩放）。
  - 保存路径不变：所有编辑仍走 `POST /documents/{doc}/ops` + `save`，`base_revision` 校验与冲突语义不变；编辑器只在本地暂存/提交 op。
  - 测试：`tests/documents.test.mjs`、`tests/office-edit.test.mjs`、`docs/plan-document-session.md` 的验收项需同步扩展。

### 5.3 许可证与安全

- **GenOffice**：Apache-2.0 允许商用/修改/分发，需保留版权与许可声明（含 NOTICE）；`ee/` 不得在生产使用；不得使用 GenOffice/Genspark 商标与 logo，fork 必须换品牌。官方打包版有默认遥测（可在设置关闭）；vendor 纯引擎无此问题。
- **Univer**：开源核心 Apache-2.0 可商用（基础表格/文档编辑、公式、格式、筛选、排序）；**图表、透视表、打印、Office 文件导入导出、实时协作、Server/AI SDK 属于商业 Office SDK**（生产需 Business/Enterprise，$99/月起）。若要完整 xlsx 体验需评估商业授权（或像 GenOffice 那样自研 xlsx 导入导出——Harness 已有 `office.rs/office_ops.rs` 基础）。
- **ONLYOFFICE Docs**：AGPLv3 或商业授权；AGPL 对闭源分发/网络服务有开源义务，商用闭源需购买商业许可（Enterprise/Developer）。
- **Collabora Online**：源码 MPL-2.0，但官网 Terms 对可执行分发包附加了专有条件；LibreOffice/soffice 为 MPL-2.0。嵌入需评估分发方式与运维。
- **Tiptap / ProseMirror**：MIT（高级扩展可能需付费账号/商业功能，按需核对）。
- **安全**：OOXML 解析要防 zip bomb/路径穿越/超大 XML（Harness 已有 `zip_guard`/预算限制）；若启动外部 GenOffice 二进制，需要签名校验、最小权限、禁用遥测；若采用 Collabora/ONLYOFFICE 服务需本地部署与鉴权，不能暴露公网。

### 5.4 工作量/风险/维护成本估算

| 路线 | 估算投入（1 FE + 1 Rust，估算非承诺） | 体验提升（主观） | 主要风险 | 维护成本 |
|---|---|---|---|---|
| A 外挂 GenOffice | 2–4 人周 | 2× 左右（但要切窗口，侧栏内无提升） | 状态割裂、品牌/遥测、上游快照镜像 | 中（跟随上游 + 启动器） |
| B1 仅 docx：Tiptap + vendor docx-engine | 6–10 人周 | 4–8×（docx 编辑/保真） | 分页渲染、OOXML 保真边界、上游包耦合 `agent-core` | 中高（需定期同步） |
| B2 仅 xlsx：Univer 开源核心 + 自建导入导出 | 4–6 人周 | 4–6×（表格交互） | 商业功能边界、公式重算仍需 LibreOffice | 中 |
| B3 仅 pptx：pptx-engine/pptx-render + 画布 | 8–12 人周 | 5–10×（幻灯片） | 复杂度最高、形状/版式/字体度量 | 高 |
| C 嵌入 Collabora/ONLYOFFICE | 4–8 人周 + 服务运维 | 8–10×（完整 Office 保真） | AGPL/商业许可、包体/进程/性能 | 高（运维 + 授权） |
| D 低成本打磨（预览 + 交互） | 1–2 人周 | 1.5–2×（感知质量） | 无法突破“非 WYSIWYG”上限 | 低 |

---

## 6. 替代路线与量化对比

> “提升幅度”是基于功能覆盖与交互形态的主观估计，不是用户实测数据；最终以可用性测试为准。

| 路线 | 做法 | 投入 | 收益 | 风险/许可 | 推荐优先级 |
|---|---|---|---|---|---|
| **R1 预览与交互打磨** | PDF 排版预览做默认主视图 + 翻页/缩放/缩略图；OfficeEditor 加撤销重做（op 栈）、去掉破坏性 confirm、xlsx 网格键盘导航/公式栏、保存后自动刷新预览并可选 LibreOffice 重算 | 1–2 人周 | 1.5–2× 感知提升；立刻缓解“效果差” | 低；不改架构 | **P0 立即做** |
| **R2 分格式引擎升级** | xlsx：Univer 开源核心网格（保留 Harness OOXML 读写）；docx：Tiptap + vendor `@genoffice/docx-engine`（Apache-2.0）做块编辑/分页；pptx：后期再上 `pptx-engine`/`pptx-render` + Konva | 4–6 周 + 6–10 周 + 8–12 周 | xlsx 4–6×、docx 4–8×、pptx 5–10× | 中；需扩展 DocOp/Block、同步上游引擎、许可声明 | **P1 推荐主干** |
| **R3 高保真文档服务嵌入** | 本地部署 Collabora Online（MPL）或 ONLYOFFICE Docs（AGPL/商业）或仅用 LibreOffice headless 做更精细的只读预览 | 4–8 周 + 运维 | 保真度 8–10×，覆盖复杂 Word/Excel/PPT | 许可/包体/性能/运维高；AGPL 需商业授权 | P2 备选（仅当必须完整 Office 能力） |
| **R4 外挂/iframe GenOffice** | 拉起 GenOffice 或内嵌其 UI，文件交接 | 2–4 周 | 2× 左右；用户需切换应用 | 架构重复、品牌、遥测、镜像同步 | 不推荐（除非转做独立 Office 产品） |

---

## 7. 推荐方案与分阶段落地建议

### 7.1 总体推荐

- **不做**：整体 fork/魔改 GenOffice 或把 GenOffice 作为 Harness 内置编辑器。
- **可选借鉴**：GenOffice 的 Apache-2.0 引擎包（尤其 `docx-engine` 的“块树 + 字节锚点 + 局部拼接”设计、`pptx-engine`/`pptx-render`）与 Tiptap/Univer 选型；其 `genoffice` CLI/agent skill 的“先读、再改、后校验（render 回看）”工作流也值得 Harness Agent 工具借鉴。
- **主干**：保留所有会话层资产，按“预览 Polish（R1）→ xlsx（Univer）→ docx（Tiptap + docx 引擎）→ pptx（画布）”分阶段替换前端编辑器内核。

### 7.2 分阶段建议

**Phase 0（1–2 周，R1）**
1. `Preview.tsx`：docx/pptx 默认“排版预览”（服务端 LibreOffice PDF 已具备），增加页码/缩放/页缩略图；xlsx 增加“排版预览/表格视图”切换的持久偏好；PDF 缓存已有 24 份（`workspace.rs:228-243`）。
2. `OfficeEditor.tsx`：加入客户端撤销/重做栈（基于 `view_revision` 重放或前后快照）；删除段落改为可撤销，去掉 `window.confirm` 的“无法撤销”提示；xlsx 表格加方向键/Tab/Enter 单元格导航与顶部公式栏；docx 段落工具条改为选区浮动/吸顶工具条；显示更友好的块标签（隐藏 `block_id` 调试信息或折叠）。
3. 保存后自动触发排版预览刷新（已有 `useQuery` invalidate 路径）；xlsx 保存后可调用现有 LibreOffice recalc 生成刷新后的预览缓存。
4. 用现有测试（`tests/documents.test.mjs`、`tests/office-edit.test.mjs`）做回归。

**Phase 1（4–8 周，R2-xlsx）**
- 引入 Univer 开源核心做 xlsx 网格视图（注意：图表/透视/打印/Office 导入导出属商业功能，先只用开源能力；导入导出继续走 Harness `office.rs` + `office_ops`，避免踩商业条款）。
- 在 `DocumentSession` 之上做适配：网格选区/编辑 → 批量生成 `SetCell/SetFormula` op，`base_revision` 不变；公式重算仍交给 `office_author` 的 LibreOffice verify 或后续本地计算引擎。
- 评估是否需要 Business 授权（仅当确认要图表/透视/打印）。

**Phase 2（6–10 周，R2-docx）**
- 引入 Tiptap（MIT）+ vendor `@genoffice/docx-engine`（Apache-2.0，保留 LICENSE/NOTICE，移除对 `agent-core` 的不必要依赖或作为内部包适配）；为 Harness 快照 `Block` 扩展 runs/表格结构，新增 `SetRunFormat` 的 run 级定位或段落快照替换 op；保持字节级保存与 zip 安全守卫。
- 先覆盖“段落富文本 + 样式 + 表格单元格 + 撤销重做”，图片/批注/修订分阶段。

**Phase 3（8–12 周，R2-pptx / 可选 R3）**
- 若 pptx 是核心场景，再引入 `pptx-engine`/`pptx-render` + 画布（或商业 Univer Slides）；否则继续“形状文本 + PDF 预览 + 缩略图”即可。
- 仅当企业客户要求完整 Word/Excel/PPT 保真时，评估本地部署 Collabora/ONLYOFFICE 作为独立“高保真模式”，并先做许可证/运维评审。

**守则**：任何阶段都不改动 `DocumentSession` 语义（冲突/草稿/lease/op log 以服务端为准）；前端编辑器只是视图；Agent 工具继续走同一 `/documents` 路径；外部代码引入必须记录版本、许可证与 NOTICE。

---

## 8. 参考链接（访问日期 2026-12-28）

- GenOffice GitHub 仓库：<https://github.com/genspark-ai/genoffice>
- GenOffice README（中文）：<https://raw.githubusercontent.com/genspark-ai/genoffice/main/docs/i18n/README.zh-CN.md>
- GenOffice CONTRIBUTING（镜像同步、引擎布局、docx 往返）：<https://github.com/genspark-ai/genoffice/blob/main/CONTRIBUTING.md>
- GenOffice 根 package.json：<https://github.com/genspark-ai/genoffice/blob/main/package.json>
- GenOffice `packages/docx-engine/package.json`（`private: true`、依赖 `@genoffice/agent-core` 等）：<https://github.com/genspark-ai/genoffice/blob/main/packages/docx-engine/package.json>
- GitHub API 仓库信息（stars/forks/license/created_at）：<https://api.github.com/repos/genspark-ai/genoffice>
- 最新 release `v0.15.893`（2026-12-26）：<https://github.com/genspark-ai/genoffice/releases/tag/v0.15.893>
- GenOffice `ee/LICENSE`（Enterprise License 例外）：<https://github.com/genspark-ai/genoffice/blob/main/ee/LICENSE>
- 千问办公帮助中心 · 工作台-幻灯片（HTML 画布、导出 PPTX/PDF/HTML）：<https://qwenwork.cn/docs/workspaces/slides>
- 阿里云文档中心 · 千问办公客户端插件（2026-11-29）：<https://help.aliyun.com/zh/qwenwork/cn-developer-client-qwplugin-a9e05bdrvqrkezkgczlonxk3j63zgkya.md>
- 阿里云开发者社区《阿里云千问办公 QwenWork详细介绍》（2026-09-19）：<https://developer.aliyun.com/article/1764645>
- 阿里云开发者社区《阿里云千问办公能力详解》（2026-12-22）：<https://developer.aliyun.com/article/1803665>
- 什么值得买《GenOffice/千问办公/豆包工作怎么选？》（2026-09-05，并列对比，非技术同源证据）：<https://post.smzdm.com/p/agg47ldw/>
- Arch Linux AUR `qwenwork-bin`（Licenses: custom，第三方打包）：<https://aur.archlinux.org/packages/qwenwork-bin>
- 第三方 QwenWork Download Hub 许可页（低权威度，仅作参考“闭源专有”）：<https://qwenwork.info/zh/license.html>
- Univer 官方“关于 Univer”（许可边界、开源 vs 商业）：<https://univer.ai/zh-CN/about/>
- Univer 定价与 FAQ：<https://univer.plus/pricing/>
- ONLYOFFICE 许可与商标指南（2026-05-20，AGPLv3/商业双授权）：<https://www.onlyoffice.com/blog/2026/05/onlyoffice-license-and-trademark-policy>
- Collabora Online MPLv2 许可说明：<https://www.collaboraoffice.com/terms/collabora-online-mplv2/>
- Tiptap 编辑器（MIT 开源，ProseMirror）：<https://tiptap.dev/product/editor>

### 仓库内证据（file:line）

- 文档会话层总览与各阶段进度：`docs/plan-document-session.md:100, 165, 212, 299, 355, 407`
- 语义 Office 操作枚举：`crates/workspace/src/documents/mod.rs:148-208`
- 快照 `Block` 当前字段：`crates/workspace/src/documents/office.rs:17-54`
- OOXML 最小拼接与 zip 保真：`crates/workspace/src/documents/office_ops.rs:1-5`
- 文档 API 路由：`crates/server/src/web/workspace.rs:122-131`
- 服务端 Office 转 PDF 与文本/表格回退：`crates/server/src/web/workspace.rs:228-243, 261-309`
- Agent 文档工具清单：`crates/core/src/tools/documents.rs:972-978`
- 前端自动保存参数：`apps/web/src/workspace/documents.ts:17-23`
- DOCX/XLSX/PPTX 编辑器实现：`apps/web/src/workspace/OfficeEditor.tsx:330-533, 160-325, 535-642`
- 预览渲染模式：`apps/web/src/workspace/Preview.tsx:162-190, 227-242`
- office_author 受管运行时与校验：`crates/core/src/tools/office_author/mod.rs:6-10, 31-39`
- 已知限制：`docs/plan-document-session.md:424-426`
