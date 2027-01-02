# 文档会话层（DocumentSession）核对与实施计划

日期：2026-12-28
范围：对照当前分支 `codex/harness-refactor` 工作树（含未提交改动）核对方案中的现状判断，并给出分阶段落地计划。本文只做规划，不修改代码。

---

## 1. 结论摘要

方案的大方向（独立于 HTTP/React 的文档领域层、统一语义操作、保存事务、冲突与恢复、人机共用一条路径）与当前代码的实际结构是吻合的，但**现状判断中有相当一部分把“目标设计”写成了“已有能力”**，不能按原描述直接开工：

- 目前**没有**任何 `DocumentSession`、文档注册表、`DocOp`、owner lease、recovery draft、文档 API 或文档 SSE 事件（全仓搜索 `DocumentSession|doc_apply|doc_open|EditorLease` 无结果）。
- `office_edit::process()` 确实是**无状态纯函数**，但它的操作模型是“按遍历序号 `id` 整段替换文本”，不是 `SetCell/SetFormula` 这类语义操作；公式单元格、受保护工作表、不改写 sharedStrings（写入 `inlineStr`）都是刻意限制（`crates/server/src/web/office_edit.rs:43-59, 138-145, 178-225`）。
- 保存目前是**手动保存**，没有自动保存；文本走 `PUT /files/content`，Office 走 `PUT /files/office-edit`，两条路各自校验 revision，且只有 `office-edit` 会把“磁盘文件已更新”映射成 409（`crates/server/src/web/workspace.rs:260-353`，`crates/server/src/web/mod.rs:728-730`）。
- 原子写**已经存在且可复用**（temp + fsync + sha256 revision 校验 + rename），见 `crates/workspace/src/files.rs:172-210`；但**没有** zip 安全检查，也没有 fsync 父目录；revision 校验是“读旧文件再 rename”的 TOCTOU 窗口。
- `watch.rs` 是“逐事件立即广播”，没有 300–500ms 稳定期；前端目前在 `main.tsx:933-954` 用 200ms 合并 query invalidation，SDK `watch()` 会消费 `/events` 并在断线后 1.5s 重连（`packages/sdk/src/workspace.ts:118-143`）。
- `ws.edits` 上限 50 **属实**，但它是 `Mutex<HashMap<String, Vec<u8>>>`，只保留每个路径的“最早一份之前快照”，满 50 个路径后新路径静默不记录，且 `diff()` 会优先用任务 checkpoint 的原始版本（`crates/server/src/web/workspace.rs:32, 275-277, 332-335, 486-491`）。
- 并发模型方面，`Access::File(file:<canonical path>)` **已经存在并被 edit/write/office verify 等使用**（`crates/workspace/src/scheduling.rs:14-27, 446-473`，`crates/core/src/tools/edit.rs:50-52`，`crates/core/src/tools/write.rs:29-31`）；但 **Web 保存/Office 编辑/上传/移动仍拿 `Access::Workspace` 全局排他锁**（`crates/server/src/web/workspace.rs:268, 319, 360, 377`），且调度器只是 FIFO claim 队列 + RAII Guard，没有心跳/owner lease/接管（`crates/workspace/src/scheduling.rs:117-130, 322-332, 423-427`）。
- 桌面端代理白名单**确实存在且是精确枚举**，新增 `/documents` 路由和方法必须同步修改，否则 403（`apps/desktop/main/main.ts:597-609`）；且代理没有 PATCH 分支。
- Agent 工具侧：`write/edit` 已经走 `Access::File` 并接入 checkpoint 的 `before_change/after_change`；`office` 工具的 `run/pack` 写 `output_path` 也接入了 checkpoint，但默认 access 是 `Access::Workspace`（`crates/core/src/tools/office_author/mod.rs:236-263, 346-408, 576-587`，`crates/core/src/session/checkpoint.rs:27-49`）。不存在“对已打开文档默认拒绝”的任何机制。
- `artifacts.rs` 的“不可变版本化快照”**属实**：SQLite 记版本号（`max(version)+1` / workspace+path 唯一），原始字节写到 `~/.harness/artifacts` 下的独立 `Files`（`crates/server/src/web/artifacts.rs:43-63, 133-185`）。

因此计划应把“P0 最小纵切”定义成：**先建真正的文档会话与文档 API（文本 + 现有 Office 块编辑能力），并让桌面代理、SDK、既有测试闭环**；自动保存、冲突恢复、草稿持久化、watcher 稳定期、Agent 工具和公式/富编辑分别放到 P1/P2/P3。

---

## 2. 现状核对表

| 能力 | 方案声称 | 实际代码证据（file:line） | 差距 / 结论 |
|---|---|---|---|
| 文档领域层 | 可放 `crates/workspace/src/documents/` 或新 crate，每路径一个 DocumentSession | 无 `documents` 模块；`crates/workspace/src/lib.rs:1-8` 只有 `files/runtime/scheduling/spill/terminal/watch/workdir`；全仓无 `DocumentSession/doc_open/doc_apply/EditorLease` | 方案描述的是目标，不是现状；需新建。落点见开放问题 1 |
| DocumentSession 字段 | doc_id / format / disk_revision / view_revision / model / dirty / staged_ops / owner lease / save_state / conflict / recovery draft | 不存在。相近只有前端局部 `doc`、`changes`（`OfficeEditor.tsx:11-17`）与服务端 `Workspace.edits`（`workspace.rs:32`） | 全部需新建 |
| 统一语义操作 DocOp | ReplaceText / SetCell / SetFormula…，人机共用 apply，带 base_revision/op_id/actor | `office_edit::Edit` 只有 `{id: usize, text: String}`（`office_edit.rs:12-16`），文本编辑器整文件覆盖（`workspace.rs:260-281`）；无 op log/actor | 需引入独立 `DocOp` 与稳定定位方式（见风险 4） |
| `office_edit.rs` 无状态 | `process()` 无状态 | 属实：`pub(super) fn process(bytes: &[u8], path: &str, edits: &[Edit]) -> Result<(Vec<u8>, Vec<Block>)>`（`office_edit.rs:43`），每次全量解析 XML、按遍历顺序生成 `id` | 现状正确；但“无状态”也意味着没有 revision/会话/租约概念 |
| Office 编辑操作范围 | 统一语义操作，含 SetCell/SetFormula | 仅支持 `docx/xlsx/pptx`（`office_edit.rs:68-73`）；xlsx 公式单元格 `editable=false`（`office_edit.rs:138-145`）；段落编辑仅允许安全子节点（`office_edit.rs:150-157`）；一次最多 2000 项、单文本 1MB、XML 预算 16MB、最多 50000 块（`office_edit.rs:44-58, 61, 172-175`） | 方案描述范围偏大；SetFormula 目前明确被拒绝 |
| 预览/编辑入口扩展名 | Office 泛指 | `Preview.tsx:13-14` 预览列表包含 docm/xlsm/odt 等；但编辑按钮只对 `docx/xlsx/pptx` 出现（`Preview.tsx:170-171`），服务端也只接受这三种 | 文档格式枚举需明确区分“可预览”与“可会话编辑” |
| 保存事务：自动保存 | 文本约 600ms、Office 1–1.5s | 无自动保存。`OfficeEditor.tsx:36-48` 点击保存调用 `ws.saveOffice`；`Preview.tsx:75-87` 点击保存调用 `ws.save`；都只手动触发 | 方案把目标写成现状；且“debian 自动保存”应为“文本自动保存” |
| 保存事务：per-doc 串行 | per-doc 串行 | 无 per-doc 锁。Web 保存/Office 编辑/上传/移动统一 `scheduling::acquire(Access::Workspace)`（`workspace.rs:268, 319, 360, 377`），是 workspace 级串行 | 需新建 per-doc 队列/锁，并把 scheduler claim 降为 `Access::File` |
| 复用 `files.rs` 原子写 | temp+fsync+expected revision+rename | 属实：`.harness-save-<pid>-<nanos>` + `write_all` + `sync_all` + 读旧文件比 sha256 revision（不符则“磁盘文件已更新”）+ `renameat`；创建模式用 `RenameFlags::NOREPLACE`（`files.rs:172-210`） | 可复用；但**没有 fsync 目录**，且“读旧文件比较 → rename”之间存在外部写入 TOCTOU（`files.rs:192-199`） |
| 保存前 zip 安全检查 | 计划做条目数/大小/路径穿越检查 | 不存在。`office_edit.rs:60` 直接 `ZipArchive::new`，仅对 XML 读取做 16MB 预算（`office_edit.rs:25-33`），未限制条目数、压缩比、单条目解压大小、`..`/绝对路径；写回用 `ZipWriter` 遍历 `src.by_index`（`office_edit.rs:255-264`） | 需新增；`zip::ZipArchive` 读时虽不落盘解压，但解压炸弹会耗尽内存 |
| 未改 zip 条目原样拷贝 | 保留 | 已做到：未变更条目 `dst.raw_copy_file(f)`（`office_edit.rs:256-263`）；变更条目用 `SimpleFileOptions::default()` 重新压缩，会丢原条目压缩方式/时间戳 | 方案后半句属实，前半句 zip 检查缺失 |
| 冲突与恢复 | 外部变化 + 草稿并存进入 Conflict，暂停自动保存，保留草稿，重新加载/覆盖（冲突副本）/另存为，恢复草稿持久化 `~/.harness/` | 只有错误文本：`Workspace.save` 用 `bad_request` 返回 400（`workspace.rs:268-278`，`mod.rs:728-730`），`files.write` 的 revision 不符也是 anyhow → `bad_request`；只有 `office_edit_put` 通过匹配错误文案 `"磁盘文件已更新"` 改映射为 409（`workspace.rs:325-352`）。前端 `Preview.tsx:132` 显示“文件已被其他程序修改”，`OfficeEditor.tsx:44-46` 只显示异常文本；无恢复草稿/冲突副本 API | 基本全部需新建；且 409 语义不统一 |
| watcher 300–500ms 稳定期 | 计划做 | 无。`watch.rs:29-70` 对 notify 每个事件立即 `broadcast::send`，只过滤 `EventKind::Access` 与 `node_modules/target/.venv`，`recent` 上限 100（`watch.rs:62-66`），broadcast 容量 256（`watch.rs:27`）；临时文件 `.harness-save-*` 被 `files::validate` 过滤（`files.rs:44`） | 需在服务端/文档层加稳定期；注意自保存回环 |
| SSE `/events` | 方案提到 SSE DocumentEvent | 已有 `GET /api/workspaces/{id}/events`（`workspace.rs:83, 399-413`），初始发 `workspace.reset`，之后 `workspace.file_changed/file_created/file_deleted`；lag 时发 `workspace.reset` 不携带重同步数据。任务事件另有 `/api/tasks/{id}/events`（`mod.rs:361`） | 可扩展事件类型；目前没有文档级事件/事件版本号 |
| 前端两套割裂逻辑 | `OfficeEditor.tsx` 与 `Preview.tsx` 割裂，建议抽共享 controller/store | 属实：`OfficeEditor.tsx:9-87` 自己管理 `doc/changes/error/saving`；`Preview.tsx:52-87` 自己管理 `editing/draft/error/saving`；`state.ts:5-19` 只有全局单个 `dirty: boolean` 与 `editOffice?: string`，`useDraft` 是聊天输入草稿（`state.ts:48-81`），不是文件 draft | 需新建共享 store/controller；`Preview` 里的 `editable` 明确排除 Office（`Preview.tsx:64`） |
| 409 / 草稿保存 | 前端串行保存队列、处理 409 | 前端无保存队列；`OfficeEditor.tsx:36-48` 用 `saving` 单布尔防重入；`Preview.tsx:75-87` 同样；`OfficeEditor.tsx:19-25` 特意把 revision 钉在打开时，不随 watcher 刷新 | 需引入 per-doc 队列与冲突状态 |
| Agent 工具集 | 新增 doc_open/doc_list/doc_read/doc_apply/doc_save/doc_save_as/doc_reload | 不存在。现有工具：`read/write/edit/…` 与 `office`（`crates/core/src/tools/mod.rs` 注册，`office_author/mod.rs:25, 155` action 枚举 `guide/status/setup/run/verify/render/unpack/pack/install_skills`） | 需新增工具并解决跨 crate 访问 DocumentStore 的问题（见 P2） |
| write/edit/office 对已打开文档默认拒绝 | 计划默认拒绝 | 无“已打开文档”概念；`write/edit` 走 `file_access`（`edit.rs:50-52`，`write.rs:29-31`），`office` 的 verify/render/unpack 走 `file_access(path)`，`run/pack` 默认 `Access::Workspace` 且 `file_writes` 声明 `output_path`（`office_author/mod.rs:236-263`） | 需在文档会话存在时新增拒绝策略，并评估对现有测试影响 |
| op 记录 actor/turn 接入 checkpoint | checkpoint 记录 op | checkpoint 只保存“改之前字节 + 改之后字节”的文件版本，且只覆盖 `edit/write` 与 `office` 的 `run/pack output_path`（`checkpoint.rs:1-6, 37-49`；`edit.rs:184-188`；`write.rs:93-102`；`office_author/mod.rs:346-408, 576-587`）；`bash`/外部修改不入 checkpoint | 需新增 actor/turn/op 记录或让 doc_apply 调用 `before_change/after_change`；不等于已有 op log |
| 全局 RWLock 替代方案 | 不要全局 RWLock，用 per-doc 串行 + owner lease | 当前调度器是进程内全局 `OnceLock<Scheduler>`（`scheduling.rs:419-421`），按 claim 队列互斥，没有 lease/heartbeat；`Access::File` 已能实现按文件 canonical 路径互斥（`scheduling.rs:446-473`） | 需新建 owner/lease 层；不能直接指望 `Access` 提供租约 |
| Web 保存 Access 改为 `Access::File` | 计划改 | 属实：Web 侧保存、office-edit、upload、move 都拿 `Access::Workspace`（`workspace.rs:268, 319, 360, 377`） | 改造时要与 per-doc 锁确定加锁顺序（风险 1） |
| `artifacts.rs` 版本化快照 | 现状依据 | 属实：`Archive` 持 SQLite `data.db` + `~/.harness/artifacts` 的 `Files`；`publish()` 读工作区文件，按 workspace+path 取 `max(version)+1`，`snapshots.write(id, bytes, None)` 写入不可变快照（`artifacts.rs:43-63, 133-185`）；`snapshot()` 按 id 读（`artifacts.rs:210-224`）；`artifact_publish` 工具要求活动桌面任务（`artifacts.rs:254-289`） | 现状判断正确；与工作文档完全分离，继续保持 |
| `ws.edits` 50 个基线 | 临时方案，上限 50 | 属实但更弱：`edits: Mutex<HashMap<String, Vec<u8>>>`（`workspace.rs:32`），仅在 `edits.len() < 50` 时插入路径的 `prior`（`workspace.rs:274-277, 332-335`），没有按文档版本/op；`changes()` 用它标 `"editor"`（`workspace.rs:449-471`），`diff()` 的 fallback 在任务原始版本之后（`workspace.rs:486-491`）；只读 2MB 原文（`workspace.rs:272`） | 方案描述偏低；实际还有“满 50 静默丢弃”“只存首份快照”问题 |
| Web 保存 API 注册位置 | 方案提 API 路径 | 路由全部在 `crates/server/src/web/workspace.rs:59-90` 的 `routes()` 里，按 `/api/workspaces/{ws.files.id}` 嵌套；`web/mod.rs:314-315` merge。现有文件保存是 `GET/PUT /files/content`、`GET/PUT /files/office-edit` 和 `GET/PUT /files/docx-edit`（后两者共用 handler，`workspace.rs:68-75`） | 无 `/documents`；新路由应加在同一 `routes()` 中以继承嵌套路径与 layer |
| SSE 消费 | 方案提 SSE DocumentEvent | SDK `Workspace.watch()` GET `base + "events"`，解析 `data:` 的 `path`，1.5s 重连（`packages/sdk/src/workspace.ts:118-143`）；`main.tsx:937-952` 收集 path 后 200ms 合并 invalidate `tree/file/changes/diff/search/delivery` | 没有 doc_id/事件版本；刷新会波及正在编辑的 file query |
| 桌面代理白名单 | 提醒需同步 | 属实且关键：`apps/desktop/main/main.ts:597-609` 精确枚举方法+路径；GET workspace 白名单 `files(/stat|content|office-edit|download|diff)?|events|artifacts|changes|project-changes`（601），PUT 只允许 `files/content` 与 `files/office-edit`（602），DELETE 无 workspace 分支（603），POST workspace 只允许 `files/upload|search|move|artifacts`（606）；无 PATCH 分支；另有 `host === "harness"` 检查（406） | 新增 documents 的 GET/POST（及可能 PUT/PATCH/DELETE）都要改这里，并补测试 |
| 预览/编辑前端 SDK | — | `workspace.ts:94-117` 有 `read/officeDocument/saveOffice/save`；`read` 返回 `x-revision/x-file-type/x-office-mode`（`workspace.ts:94-102`，服务端 `workspace.rs:228-241`）；`save` 把 revision 放 query，`saveOffice` 放 JSON body | 新文档 API 需同步 SDK 类型与方法 |
| 工作树未提交改动 | — | `git status`：修改 `crates/core/src/runtime/executor.rs`、`manager.rs`、`mod.rs`、`crates/core/src/session/mod.rs`；新增 `crates/core/src/runtime/manager/`、`crates/core/src/runtime/store.rs`、`crates/server/src/storage/` | P0/P1 应避开 runtime 重构文件；若 lease/heartbeat 要接入 runtime 需先与当前重构协调 |
| 测试入口 | 方案提醒 | `package.json`：`test:office` = build + `node --test tests/office.test.mjs`；`test:desktop` 串行跑 `tests/workspace.test.mjs`、`tests/office-edit.test.mjs` 等；`tests/office-edit.test.mjs:8-62` 用 python3 zipfile 造夹具 + Playwright 点击保存/验证外部修改 409 文案 | 新增 `tests/documents.test.mjs` 并加入 `test:desktop`；纯前端单测目前没有独立入口，可沿用现有 node --test + 前端构建检查 |

---

## 3. 重大偏差清单（不超过 10 条，按影响排序）

1. **没有文档领域层/文档 API/Op 模型**：`DocumentSession`、`DocOp`、`EditorLease`、recovery draft、`/documents` 路由均不存在；方案把目标结构写成了“现状依据”。（依据：`crates/workspace/src/lib.rs:1-8`、`crates/server/src/web/workspace.rs:59-90`）
2. **Office 编辑不是语义操作**：只有按块序号整段替换文本，`SetFormula` 被明确禁止（公式单元格 read-only），不支持换行/多段落插入，且块 ID 是遍历序号、随内容变化不稳定。（`office_edit.rs:12-16, 43, 138-145, 150-157`）
3. **没有自动保存**：文本/Office 都是手动点击保存，不存在 600ms / 1–1.5s 自动保存节流。（`OfficeEditor.tsx:36-48`、`Preview.tsx:75-87`）
4. **409 冲突语义未统一**：`files/content` 保存失败是 400，`files/office-edit` 靠错误文案匹配改 409；`files.write` revision 检查与 rename 之间仍有 TOCTOU。（`workspace.rs:268-278, 325-352`、`mod.rs:728-730`、`files.rs:192-199`）
5. **zip 安全检查缺失**：只有 16MB XML 读取预算，没有 zip 条目数/解压总量/压缩比/路径穿越检查；写回时变更条目重压缩会改变原条目属性。（`office_edit.rs:25-33, 43-61, 255-264`）
6. **watcher 无稳定期，且事件模型会与编辑态打架**：服务端逐事件广播；前端 200ms 合并 invalidate 会连带刷新正在编辑的 file query，OfficeEditor 只能把 revision 钉死来规避，见 `OfficeEditor.tsx:19-25`、`main.tsx:937-952`。（`watch.rs:29-70`）
7. **并发控制仍是 workspace 级互斥，没有 lease**：Web 保存/Office 编辑/上传/移动都拿 `Access::Workspace`；`Access::File` 仅 Agent 工具使用；调度器没有心跳/接管。（`workspace.rs:268,319,360,377`、`scheduling.rs:14-27, 446-473`）
8. **前端不是“两套组件但共享机制”，而是两套完全独立的本地状态与保存路径**：`state.ts` 只有全局 `dirty` 和单个 `editOffice`，`useDraft` 是聊天输入草稿；`Preview` 的 `editable` 还显式排除 Office。（`state.ts:5-19, 48-81`、`Preview.tsx:52-87, 64`）
9. **Agent 侧没有“已打开文档默认拒绝”，checkpoint 只是文件前后镜像**：`edit/write/office` 直接改盘，checkpoint 只记录 before/after 字节，无 actor/turn/op 记录；`bash` 不入 checkpoint。（`checkpoint.rs:1-6, 27-49`、`edit.rs:184-188`、`write.rs:93-102`、`office_author/mod.rs:236-263, 346-408`）
10. **桌面代理白名单必须同步，且不支持 PATCH**：当前白名单是精确正则枚举，新文档路由必须显式加入 GET/PUT/DELETE/POST 分支；`serve()` 没有 PATCH 处理。（`apps/desktop/main/main.ts:597-609`、`486, 604-606`）

---

## 4. 关键风险与陷阱

1. **锁顺序与死锁**：拟同时存在三层互斥——`scheduling::Access::File(file:<canonical>)` 的全进程调度 claim、DocumentService 的 per-doc 异步锁、保存队列。必须约定唯一顺序并在测试里覆盖并发 `doc_apply`/`save`/Agent `edit`。当前 `workspace.rs` 是先拿 scheduler guard 再 `spawn_blocking`（`workspace.rs:268-273`），若在持有 per-doc 锁期间再 `scheduling::acquire(...).await`，可能与 Agent 工具相反顺序死锁。
2. **revision 校验 TOCTOU 与自保存回环**：`files.write` 先 `read_at` 比对 digest 再 `renameat`（`files.rs:192-199`），外部程序在两步之间写入会被覆盖；同时 `notify` 会把自身 rename 当 `file_changed` 广播，若自动保存只靠 watcher 判断“外部修改”，会把自己触发的保存误判成冲突。需要记录“本会话最近写入的 revision + mtime/inode”，并忽略与自身写入匹配的事件（或 watcher 300–500ms 合并后按 digest 比较而非事件计数）。
3. **原子写缺 fsync 目录**：`file.sync_all()` 后直接 `renameat`（`files.rs:189-199`），崩溃时目录项可能未落盘。若要强化持久性需在 `files.rs` 的写路径对父目录 `sync_all`（并保留 `NOFOLLOW`/pinned root 语义）。
4. **块 ID 不稳定，staged_op 不能直接引用 block id**：`office_edit::process` 每次按遍历顺序重新编号 `id = blocks.len()`（`office_edit.rs:104-115`），插入/删除段落或外部修改后旧 id 会漂移。DocOp 必须携带 `base_revision` 或以稳定定位符（docx 段落/文本 run、xlsx `sheet+cell`、pptx `slide+shape`）表达；同时服务端要拒绝 `base_revision != session.view_revision` 的 op，而不是像前端现在那样把 revision 钉死（`OfficeEditor.tsx:19-25`）。
5. **OOXML 保真与共享字符串**：xlsx 编辑把字符串写成 `inlineStr`（`office_edit.rs:199-202`），不会更新 `xl/sharedStrings.xml` 与 calcChain/维度信息；公式单元格被拒绝；变更条目重压缩不保留原压缩参数。方案的“未改条目原样拷贝”已有（`raw_copy_file`），但新增语义操作（如 SetFormula）会牵动缓存值、共享字符串引用计数、sheetDimension，必须明确范围与校验（可复用 `office_author` 的 verify/render 能力，但那是另一条工具路径）。
6. **zip 解压炸弹与路径穿越**：`office_edit.rs:60` 直接打开任意 zip，读 `xml_part` 时才按 16MB 截断（`office_edit.rs:25-33`）；未限制条目数、单条目解压上限、总解压量、压缩比、名称中的 `..`/绝对路径/重复条目。即使只在内存中解压，恶意大条目也会导致 OOM；需要在 DocumentService 的“打开/保存前校验”统一实现。
7. **恢复草稿的落盘位置与权限**：方案说持久化到 `~/.harness/`；当前 `Files::open` 要求传入根目录（`files.rs:68-72`），而 `crates/workspace` 本身不知道 home，`Workspace::open(home)` 在 server 侧（`workspace.rs:39-56`）。草稿放在 `~/.harness/` 下需处理目录创建、0600 权限（`files.rs:187` 已用 `0o600`）、多进程/多窗口同 workspace 的互斥、以及草稿清理/体积上限。二进制 Office 建议保存“基线快照 + staged_ops”或完整物化字节，不要让 JSON 无限膨胀。
8. **SSE 事件设计**：现有 `/events` 是 workspace 级、无 doc_id、lag 时只发 `workspace.reset`（`workspace.rs:399-413`）。扩展文档事件时要考虑：是否复用同一 SSE；事件是否携带 `doc_id/op_id/view_revision`；lag 后客户端如何全量重同步；`main.tsx` 现有 200ms invalidate 是否会与文档本地草稿状态冲突。
9. **前端状态改造的兼容性**：`state.ts` 的 `dirty` 驱动 `preview()`/`closeFile()` 的确认弹窗（`state.ts:27-43`），`OfficeEditor` 和 `PreviewContent` 各自 `usePanel.setState({ dirty })`（`OfficeEditor.tsx:26-34`、`Preview.tsx:66-74`）。引入 per-docId store 后必须保留“切文件/关标签未保存确认”和 `beforeunload`，同时避免两个组件互相覆盖全局 dirty。
10. **桌面代理与测试**：新路由不加白名单会 403；若用 PATCH 必须改 `serve()` 的方法分支（当前只有 GET/PUT/DELETE/POST，`main.ts:597-606`）。端到端测试依赖 `pnpm build` 后跑 `test:desktop`，`tests/office-edit.test.mjs` 依赖 python3 zipfile 与 Playwright（`package.json`、`office-edit.test.mjs:8-20`）；新测试要沿用该模式，并保持现有 `files/office-edit` 兼容或同步改测试/前端。
11. **工作树未提交的 runtime 重构**：`crates/core/src/runtime/*`、`crates/core/src/session/mod.rs`、`crates/server/src/storage/` 正在改；若 DocumentService 需要拿到当前 `task/turn/actor`（用于 op 记录），很可能要碰 session/runtime 上下文，必须与当前重构协调，避免基于旧接口写死。
12. **`ws.edits` 迁移的兼容性**：`changes()`/`diff()` 依赖 `ws.edits` 与 `task.history`（`workspace.rs:449-517`），前端 Changes 页依赖这些返回。用 op log + checkpoint/artifact 取代 50 上限前，需要保留旧字段形状或提供迁移期双写；且 `ws.edits` 只存 2MB 以内原文（`workspace.rs:272`），大文件 diff 本来就走任务 checkpoint 或不可用。
13. **工具/服务跨层访问**：Agent 工具在 `crates/core`（`tools/mod.rs` 注册），DocumentService 若放在 `crates/workspace` 或 `crates/server`，工具如何访问它（task-local、runtime 注入、全局注册表）是架构关键；现有 `crates/core/src/tools/office_author/mod.rs` 只通过 `Files` 与 `checkpoint` task-local 工作，没有 server 状态依赖。

---

## 5. 分阶段实施计划

> 约定：每阶段先补验收测试再合并；不修改 `crates/core/src/runtime/*` 与 `crates/server/src/storage/*` 的未提交内容，除 P2 明确需要外不触碰。所有新路由继续挂在 `crates/server/src/web/workspace.rs:60-89` 的嵌套 Router 下，沿用既有 `/api/workspaces/{id}` 鉴权与 body limit。

### P0：最小纵切（文档会话 + 文档 API + 桌面/SDK 闭环） ✅ 已落地（2026-12-28）

**目标**：引入真正的 `DocumentSession` 与 `/documents` API，文本和现有 Office 块编辑都走 `documents` 路径；支持打开、应用操作、保存、重载、放弃、409 冲突基础语义；不引入自动保存与持久化草稿。

**涉及文件**：
- 新增 `crates/workspace/src/documents/mod.rs`（及子模块）：
  - `DocumentId`（建议 `sha256(workspace_id + "\0" + normalized_path)` 或短随机 id 注册表）、`DocumentFormat`（Text/Docx/Xlsx/Pptx）、`DocOp`（P0 至少 `ReplaceText` 文本整文替换与 `ReplaceOfficeBlock { id, text }`，带 `op_id/base_revision/actor`）、`DocumentSession`、`DocumentStore`。
  - 注册表按规范化路径管理 session；per-doc 使用 `tokio::sync::Mutex`（或每 doc 一个 actor task）串行；不引入全局 `RwLock`。
  - 会话字段先落：`doc_id/format/disk_revision/view_revision/dirty/staged_ops/save_state/conflict`；owner lease 可先留空结构或简单单 owner 标记，复杂心跳留给 P1。
  - 复用 `office_edit::process` 的纯逻辑（需要把 `office_edit.rs` 的业务部分提升/移动到可被 workspace crate 或 server 复用的位置，注意它目前 `use super::*` 依赖 server 模块，见风险/开放问题 1）；文本能力直接组合 `Files::read/write`。
  - 保存走 `Files::write`（`files.rs:172-210`）；`Save` 前对比 session 记录的 `disk_revision` 与当前 `files::digest`，不一致返回结构化 Conflict（`code/disk_revision/base_revision`）。
- 修改 `crates/server/src/web/workspace.rs`：
  - `routes()` 增加 `GET /documents?path=...`（打开或获取会话快照）、`POST /documents/{doc}/ops`、`POST /documents/{doc}/save`、`POST /documents/{doc}/reload`、`POST /documents/{doc}/resolve`、`POST /documents/{doc}/discard`；错误统一映射 409 冲突（不要再用错误文案匹配，改写 `workspace.rs:340-352` 的方式）。
  - 原有 `PUT /files/content`、`GET/PUT /files/office-edit` 暂时保留兼容（内部可委托给 DocumentStore 或继续旧路径），避免 `tests/workspace.test.mjs`、`tests/office-edit.test.mjs` 立刻失败。
  - 先把文档保存的调度 claim 从 `Access::Workspace` 改为 `Access::File(format!("file:{}", canonical))`（复用 `scheduling::file_access` 的 canonical 规则，`scheduling.rs:446-473`），明确加锁顺序（建议先取得 scheduler guard，再进入 per-doc 锁；不要跨 await 持锁交错）。
- 修改 `apps/desktop/main/main.ts`：在 `serve()` 的 GET/POST 白名单（`main.ts:597-609`）加入 `/api/workspaces/{id}/documents` 与 `/documents/{doc}/(ops|save|reload|resolve|discard)`（若 P1 引入 PUT/PATCH 一并处理）；保持 workspace id 前缀校验。
- 修改 `packages/sdk/src/workspace.ts`：增加 `documents` 相关类型与方法（`openDocument/applyOps/saveDocument/reloadDocument/resolveConflict/discardDocument`），保留旧 `save/saveOffice` 兼容。
- 测试：新增 `tests/documents.test.mjs`（或先作为 `tests/office-edit.test.mjs` 的并行用例），使用 `tests/support/desktop.mjs` 启动应用，通过桌面代理调用新 API（验证白名单已放行），覆盖：打开文本/Office 文档、`ops` 后 `view_revision` 变化、保存后磁盘 revision 更新、外部改写后保存返回 409、reload 后会话同步、discard 清空草稿/不写盘；后端正交加 zip 安全校验单测（见 P1 也可提前）。

**验收标准**：
- `GET /api/workspaces/{id}/documents?path=...` 对同一规范化路径返回同一 `doc_id`，对不同路径/不同 workspace 不冲突；跨 `/` 规范化（`a/../b`、重复斜杠）被 `files::validate` 拒绝或稳定归一。
- 文本与 docx/xlsx/pptx 均能通过 `/documents/.../ops` + `/save` 完成一次编辑；保存后重读磁盘字节 digest 等于返回 revision。
- 外部修改磁盘后 `POST /save` 返回 409（不是 400），且不覆盖磁盘内容；`reload` 后会话 `disk_revision` 更新。
- 桌面端经代理访问新 API 不再 403；Electron 直接访问服务器测试同样通过（覆盖白名单未漏）。
- 现有 `tests/workspace.test.mjs`、`tests/office-edit.test.mjs` 仍通过（旧接口兼容）；`cargo test -p harness --offline` 与 `cargo test -p harness-core --offline` 通过；`pnpm build:ui` 通过。

**P0 进度（2026-12-28）**：
- 已新增 `crates/workspace/src/documents/`（`mod.rs` 会话/Store/DocOp/DocError/保存与冲突处理/owner lease；`office.rs` 承接原 server `office_edit.rs` 的 docx/xlsx/pptx 块编辑；`zip_guard.rs` zip 打开前/写回前安全校验）。
- 已新增服务端路由 `GET /documents?path=...`（及无 path 列会话）、`POST /documents/{doc}/ops|save|reload|resolve|discard`；冲突统一 409 结构化 JSON；旧 `files/content`、`files/office-edit`、`files/docx-edit` 保留兼容且 revision 冲突统一 409（`files.rs` 用 `RevisionConflict` 类型而非文案判断）；Web 保存/Office 编辑调度锁降为 `Access::File`，加锁顺序为 scheduler file guard → per-doc session mutex（测试/注释记录）；`files/move` 对 dirty 会话返回 409 `unsaved_changes`，clean 会话自动失效。
- 已同步桌面代理 `apps/desktop/main/proxyRules.ts`（GET `documents`、POST `documents/{doc}/(ops|save|reload|resolve|discard)`，不引入 PATCH）与 `packages/sdk/src/workspace.ts` 文档类型/方法；新增 Rust 单测与 `tests/documents.test.mjs`（含 desktop 代理真机测试）。
- P0 文档 API 请求体契约（已实现）：`GET /api/workspaces/{ws}/documents?path=<相对路径>&client_id=<可选>` 打开/获取快照（无 `path` 返回会话数组）；`POST /documents/{doc}/ops` body `{ops:[{op_id, base_revision, actor?, kind:"replace_text", text} | {op_id, base_revision, actor?, kind:"replace_office_blocks", edits:[{id,text}]}], client_id?}`；`POST /documents/{doc}/save` body `{client_id?, revision?}`；`POST /documents/{doc}/reload|discard` body `{client_id?}`；`POST /documents/{doc}/resolve` body `{action:"reload"|"overwrite"|"save_as", path?:"save_as 目标相对路径", client_id?}`。冲突响应 `{error, code:"conflict", doc_id, path, base_revision, disk_revision}`（HTTP 409）；其余错误 `{error, code}`，`revision_mismatch`/`lease_conflict`/`unsaved_changes`/`exists` 均为 409，`invalid_input`/`read_only`/`unsupported_format` 为 400，`not_found` 为 404，`too_large` 为 413。
- P0 按决策延后到 P1/P2/P3：自动保存、恢复草稿持久化、文档 SSE 事件与 watcher 稳定期、前端切换新 API、Agent doc_* 工具与默认拒绝、SetFormula/富编辑。

### P1：Phase 1（保存事务、自动保存、冲突与恢复、watcher 稳定期、前端共享 controller）

**目标**：把 P0 的会话做成可日常使用的文档服务：per-doc 串行保存队列、自动保存、完整冲突解决与恢复草稿、zip 安全检查、watcher 防抖、前端按 docId 共享状态并处理 409/SSE。

**涉及文件**：
- `crates/workspace/src/files.rs`：在保留 pinned-root/NOFOLLOW 与 `revision` 语义的前提下，补父目录 `sync_all`；评估把“读旧文件 hash → rename”改为更短的临界区或文档层持有跨进程文件锁（至少记录已知 TOCTOU 并在文档锁内串行）。
- 新增 zip 安全校验（建议 `crates/workspace/src/documents/zip_guard.rs` 或放在 office 模块旁）：限制条目数（如 ≤4096）、单条目/总解压大小、压缩比、拒绝绝对路径/`..`/重复名/NUL；在打开与保存前执行；保持 `process()` 对已通过校验的字节做纯变换。
- 文档服务保存事务：
  - per-doc 保存队列（`save_state: Idle/Queued/Saving/Conflict`），同一 doc 的 op 合并/串行落盘；不同 doc 可并行；`scheduling::Access::File` 只在最终落盘临界区持有。
  - 自动保存：文本约 600ms、Office 1–1.5s 去抖；有 Conflict 时暂停自动保存；保留手动保存接口；写前比对 `disk_revision`，外部变更进入 Conflict 并保留 `staged_ops`。
  - `Conflict` 状态 + `resolve`：`reload`（丢弃草稿重新读盘，或保留草稿另存）、`overwrite`（生成冲突副本如 `name (conflict YYYYMMDD-HHmmss).ext` 后再覆盖/或分别写入，需与用户确认路径规则）、`save_as`（另存到工作区新路径，复用 `files.rs` 校验/原子写）。
  - 恢复草稿持久化：在服务器启动处（`Workspace::open(home)`，`workspace.rs:39-56`）初始化 `~/.harness/documents/<workspace_id>/`（或 `document-drafts`），存储 `{base_revision, format, staged_ops, base_snapshot_path?}`；建议文件而非 SQLite，0600 权限，去抖落盘，成功保存/明确 discard 后清理；启动加载时若 `base_revision != 磁盘 revision` 进入 Conflict。
  - 从 `workspace.rs` 移除/替换 `ws.edits` 50 上限逻辑（或保留双写；见风险 12），改为由 DocumentStore 提供 editor 变更跟踪给 `changes()`/`diff()`。
- `crates/workspace/src/watch.rs` 与 SSE：
  - 对同一路径事件加 300–500ms 合并稳定窗口（或由 DocumentService 对 `workspace.file_changed` 做 per-path 去抖后再比较 digest），忽略 `.harness-save-*` 与自身写入（结合 `files.rs:44` 的 validate 过滤）。
  - 扩展 `/events` 事件：`workspace.document_changed` / `workspace.document_conflict` 等，携带 `doc_id`、`view_revision`、`disk_revision`；lag 的 `workspace.reset` 保留，客户端收到 reset 重拉打开的文档快照（`workspace.rs:399-413`）。
  - 统一错误响应：409 JSON `{error, code: "conflict", doc_id, base_revision, disk_revision, conflict_copy?}`，修改 `workspace.rs:260-281` 与 `office_edit_put` 的错误映射（不再靠字符串包含匹配）。
- 前端：
  - 新增 `apps/web/src/workspace/documents.ts`（或 `useDocumentController.ts` + zustand store）：按 `doc_id`（或规范化 path 作为 key，待 P0 定）保存 draft/staged_ops/save_state/conflict/view_revision；提供 `open/apply/save/reload/resolve/discard`，串行保存队列与 409 处理。
  - 改造 `apps/web/src/workspace/OfficeEditor.tsx` 与 `Preview.tsx` 的文本/Office 编辑都走 controller；去掉各自的 `saving` 单布尔与本地 draft 分叉；保留 `beforeunload`、切换确认；`state.ts` 的全局 `dirty` 改为由 controller 派生（多文档任一 dirty 时确认）。
  - `main.tsx:933-954` 的 watcher invalidation 增加对文档会话的协调：自身保存触发的 file 事件不重置正在编辑的 draft（可通过 revision/digest 或事件 `origin` 字段判断）。
- 桌面代理：`apps/desktop/main/main.ts:597-609` 若 P1 新方法/路径变化同步更新。
- 测试：扩展 `tests/documents.test.mjs`（自动保存等待阈值、外部写触发 Conflict 且暂停自动保存、reload/overwrite 冲突副本/save_as、恢复草稿在重启后恢复、zip 炸弹/路径穿越拒绝、watcher 连续写不抖动）；`tests/office-edit.test.mjs` 保持通过或同步改到新 controller；SDK 类型检查随 `pnpm build:ui` 验证。

**验收标准**：
- 自动保存在 600ms/1–1.5s 去抖后只发生一次写盘；同一文档并发 20 次 op/save 不出现乱序、不丢 op、不产生重复 revision 冲突。
- 外部修改某文档后：自动保存暂停，状态为 Conflict；选择 reload 后磁盘内容加载且草稿按规则处理；选择 overwrite 生成可识别的冲突副本且不静默丢草稿；选择 save_as 写入新路径并通过 `files::validate`。
- 保存中途杀进程（或模拟崩溃）后重启，未保存 draft 能从 `~/.harness/` 恢复，且容量/数量受上限约束、权限 0600。
- zip 安全单测覆盖条目数超限、单条目/总解压超限、压缩比异常、`..`/绝对路径、重复条目、非 zip 输入。
- 两个文档保存互不阻塞（per-doc 串行而非全局），Web 保存不再拿 `Access::Workspace`；与 Agent `edit` 同文件的并发由 `Access::File` + per-doc 锁互斥且无死锁测试。
- 全部现有测试 + 新测试通过；`pnpm build:ui` 通过。

**P1 进度（2026-12-28）**：已完成（P1 范围内除“跨独立进程租约共享”列为已知限制外全部落地）。

- **草稿持久化（`crates/workspace/src/documents/drafts.rs`）**：
  - 布局 `~/.harness/document-drafts/<workspace_id>/<doc_id>.draft`（由 `Workspace::open(home)` 传入 `home.join("document-drafts").join(files.id)`）；单文件信封 = 4 字节小端 header 长度 + JSON header `{doc_id, path, format, base_revision, view_revision, updated_at, staged_ops}` + gzip 压缩的基线文件字节；临时文件 + 原子 rename 写入，文件权限 `0600`。
  - 上限：每工作区 64 份、单份压缩后 ≤8 MiB、TTL 30 天；`save/load/list` 时按 `updated_at` 裁剪最旧/过期项；两处单测覆盖容量裁剪、过期裁剪、超限拒绝与 0600。
  - 触发时机：`DocumentStore::apply` 成功暂存后同步落盘（**偏差**：计划提“去抖落盘”，实际改为每次 apply 同步写压缩草稿，避免进程被杀丢失最后一次暂存；草稿体积有上限，写入耗时可控）；保存成功（仅当所有 staged ops 已提交且不 dirty 时清理）、`discard`、`reload`、`overwrite`、`save_as` 旧会话、`forget_path`/删除文件时清理；`discard` 在会话不存在但草稿存在时也可清理孤儿草稿。
  - 恢复：`GET /documents/drafts` 列出可恢复草稿（排除当前已打开会话，带 `disk_changed` 标记）；`POST /documents/{doc}/restore` body `{client_id?}` 校验 `base_revision` 并重放 ops，磁盘 revision 已变则恢复后直接进入 Conflict（保留 staged ops 且不清草稿）；已有 dirty 会话时返回 409 拒绝覆盖。
- **保存并发与正确性（`crates/workspace/src/documents/mod.rs`）**：
  - 每个 doc handle 独立 `save: Mutex<()>`（同 doc 保存串行）+ 会话锁仅保护内存状态；保存分两阶段：会话锁内校验/读盘/置 `Saving`/拍快照（view、view_revision、commit_count、disk_revision）→ 释放会话锁做 `Files::write`（原子写 + revision 校验）→ 重拿会话锁提交。成功时若 `view_revision` 未变清空 staged ops，否则只 `split_off(commit_count)` 清已提交前缀并保留保存期间新增的 op（仍 dirty）；失败/冲突保留 staged ops 与草稿。
  - 测试：`apply_during_save_is_not_lost_and_different_docs_save_in_parallel`（a.txt 保存暂停时 b.txt 可保存、a.txt 可继续暂存）、`twenty_ops_during_save_are_kept_in_order`（保存中 20 次 op 全部保留并最终落盘）、`text_ops_validate_base_revision_are_idempotent_and_save_atomically` 等。
  - 锁顺序保持不变：scheduler `Access::File` guard → per-doc 会话锁；DocumentStore 不反向获取 scheduler。
- **owner lease（后端 + 路由 + 前端）**：
  - 新增 `POST /documents/{doc}/lease` body `{client_id, action?: "acquire"|"renew"|"heartbeat"|"release"|"takeover"}`（默认 acquire；heartbeat 同 renew）；返回完整 `DocumentSnapshot`；冲突 409 `lease_conflict`。保留 `GET /documents?path=...&client_id=...` 的隐式获取/`read_only` 语义；Agent 不占 lease。
  - 前端 `clientId()` 存 `sessionStorage["harness.document.client_id"]`；编辑开始时 `acquire`，每 10s `renew`（TTL 30s），保存的 `client_id` 也是同一 id；取消/关闭/卸载时 `release`（TTL 兜底）；`lease_conflict` 时切换只读条并提供“接管”（`takeover`）。桌面代理白名单与 `packages/sdk/src/workspace.ts` 的 `leaseDocument/drafts/restoreDocument` 同步。
  - **已知限制/偏差**：lease 目前存在各后端进程的内存 `DocumentStore` 中；桌面端每个窗口启动独立后端进程，因此 lease 冲突只在共享同一后端的客户端/测试间生效，两个独立桌面窗口不会互相看到 lease（见“未决风险”）。
- **watcher 稳定期与自保存忽略（`crates/workspace/src/watch.rs` + `DocumentStore::check_path`）**：
  - watcher 原始事件只送入独立 debounce 线程（`std::sync::mpsc` + `recv_timeout`），按路径 400ms 稳定窗口合并（连续写入重置 deadline），再广播 `workspace.file_changed/file_created/file_deleted`；忽略 `.harness-save-*`（`files::validate` 拒绝该前缀）、`node_modules/target/.venv`；单测覆盖快速写入合并与临时文件过滤。
  - `Workspace::open` 监听无 `doc_id` 的文件事件，`spawn_blocking` 调 `DocumentStore::check_path(path)`：与 session `disk_revision` 比较，自保存（相同 revision）忽略不误报；dirty 且磁盘变化 → 置 Conflict、落草稿、发 `document_conflict`；clean 且磁盘变化 → `reset_from_disk` 并发布 `document_changed(origin="external")`；文件删除时 dirty → 空 disk_revision 冲突，clean → 移除会话。单测覆盖自保存忽略与外部冲突。
- **SSE 事件（复用 `/events`）**：
  - 新增 `workspace.document_changed` / `workspace.document_conflict`，载荷 `{type, path, doc_id, view_revision, disk_revision, origin}`（`origin` 为保存方 `client_id`，Agent/内部保存为 `"agent"`，watcher 外部变化为 `"external"`；冲突事件的 `disk_revision` 是冲突的磁盘版本）；保留 `workspace.file_changed` 等旧事件和初始/lag `workspace.reset`。
  - 前端 `main.tsx`：收到 `workspace.reset` 时 `handleWorkspaceEvent` 重拉所有打开文档快照并刷新草稿列表；`document_changed/conflict` 交给 controller；忽略 `origin === 自己 client_id` 的事件；200ms 合并的 query invalidation 对正在编辑（editing/dirty/conflict）文件的 `["file", ws, "/path"]` 查询跳过，避免 watcher 刷新覆盖草稿；旧 file_changed 仍刷新 tree/changes 等。
  - 其它 actor 保存且本地干净时 controller 用 `refreshSnapshot` 同步；本地脏时服务端 watcher/下一次保存进入 Conflict 并保留草稿（前端 `document_conflict` 立即展示冲突条并暂停自动保存）。
- **前端统一文档 controller（`apps/web/src/workspace/documents.ts` + `DocumentBars.tsx`）**（注：旧版数字块编辑 `editOfficeBlock`/`edits` 链路已于 2026-12-30 清理删除，现行 DOCX 编辑走 `pendingOps`/`drafts`/`applyDocxBatch`）：
  - zustand `useDocuments` 以路径为 key 保存 `{docId, format, snapshot, text, edits, dirty, saving, conflict, error, notice, readOnly, composing, editing, editRequested, autoRetry, lastSavedAt}`；per-path promise 串行队列；动作 `openDocument/beginEdit/editText/setComposing/flushApply/saveDocument/autoSave/reloadDocument/discardDocument/resolveConflict(save_as)/takeover/endEdit/cancelEdit/refreshDrafts/restoreDraft/discardRecoverableDraft/handleWorkspaceEvent/refreshSnapshot`。
  - 自动保存：默认开（`localStorage["harness.documents.autosave"] !== "off"`），仅 `needsSave`（本地文本/块差异或 snapshot.dirty）且非 Conflict/只读/IME composition/大文件时触发；apply 去抖 250ms；文本 600ms、Office 1200ms 空闲去抖；手动保存按钮与 Ctrl/Cmd+S 立即触发；非冲突自动保存失败 2s 后重试 1 次（结构性不可重试错误如 `invalid_input/not_found/too_large/exists` 除外）；冲突即清除定时器并暂停直到处理；大文件阈值：文本 2 MiB、Office 8 MiB（`TEXT_AUTOSAVE_MAX_BYTES` / `OFFICE_AUTOSAVE_MAX_BYTES`），超限显示“已暂停自动保存，请手动保存”提示。
  - 冲突操作：`ConflictBar` 提供“重新加载”（`window.confirm` 二次确认，丢草稿重读）、“覆盖磁盘”（confirm 说明会备份外部版为同目录 `name.conflict-YYYYMMDD-HHMMSS.ext` 后写草稿）、“另存为…”（内联输入工作区内相对路径，成功后跳到新文件）；状态显示 `未保存/保存中…/已保存/冲突：磁盘文件已更新/保存失败`，配合 `ConflictBar` 的“文件已被其他程序修改”文案兼容旧测试。
  - `state.ts` 全局 `dirty` 改为 controller 根据所有打开文档 `dirty` 任一派生（同步写 `usePanel`），关闭/切换仍用 `window.confirm`，dirty 时挂 `beforeunload`；`setLeaveHandler` 在切文件/关标签时丢弃服务端会话、清理草稿并释放 lease。`OfficeEditor.tsx`、`Preview.tsx` 均改走 controller（保留只读预览、手动保存、搜索分页、IME）；`Panel.tsx` 顶部渲染 `DraftBanner`（全局可恢复草稿列表），文件预览区渲染单文件 `DraftPrompt`（恢复/丢弃，不静默重放；恢复后通过 `editRequested` 自动进入编辑，磁盘变化时显示冲突条）。
- **桌面代理**：`apps/desktop/main/proxyRules.ts` GET 白名单新增 `documents/drafts`，POST 文档动作新增 `restore|lease`；不引入 PATCH/PUT。
- **测试**：
  - Rust：`cargo test -p harness-workspace --offline` 47 passed（新增 drafts 3、mod 保存/租约/watcher/通知/并发等 8、watch 2）；`cargo test -p harness --offline` 28 passed；`cargo test -p harness-core --offline` 88 passed。
  - 端到端 `tests/documents.test.mjs` 5 个用例：代理白名单（含 drafts/restore/lease 与 PATCH 拒绝）、P0 API、P1 API（lease acquire/renew/conflict/takeover/release、0600 草稿与保存清理、SSE `document_changed` 载荷/自保存不冲突/clean 外部同步/changed 与 conflict、watcher 400ms 合并与 `file_changed` 保留）、P1 UI（文本自动保存只写一次、外部修改后自动保存暂停并保持草稿、覆盖备份冲突副本、重新加载确认、重启后草稿提示恢复且磁盘变化进入冲突、不静默重放）、Office 自动保存只写一次。`node --test tests/documents.test.mjs` 5 passed；`node --test --test-concurrency=1 tests/office-edit.test.mjs tests/workspace.test.mjs` 2 passed（旧测试全部保持通过，仅在 `ConflictBar`/`StatusLabel` 文案分层上做兼容调整）。
- **P1 验收对照**：
  - 自动保存 600/1200ms 去抖后只写一次：E2E 通过 mtime 稳定断言（文本 + docx）。
  - 同 doc 并发 20 次 op/save 不乱序不丢 op：Rust 单测通过（保存中 20 op 保留并最终写盘）；不同 doc 并行保存通过。
  - 外部修改暂停自动保存并进入 Conflict、reload/overwrite 备份冲突副本/save_as 不覆盖已有：Rust + E2E 通过（save_as 不覆盖已有在 P0 API 测试中覆盖，UI 覆盖 reload/overwrite）。
  - 重启恢复草稿提示、0600、容量/数量/TTL 上限、磁盘变化进入冲突：Rust 单测 + E2E 通过（E2E 覆盖重启提示/磁盘变化冲突/不静默重放与 0600）。
  - zip 安全：P0 已实现 `zip_guard.rs`（条目数/大小/压缩比/路径穿越/重复名/NUL），A6 不回归。
  - 现有测试与 `pnpm build:ui` 全部通过。
- **未决风险 / 偏差**：
  1. lease 为进程内状态（见上）；跨进程/跨窗口需要文件锁或共享后端后才能共享租约，P2/P3 视需要处理。
  2. 草稿落盘为 apply 时同步写压缩文件（非异步去抖）；大文件每次输入会写草稿文件（仍受 8 MiB 压缩上限与 64 份限制），后续可改为去抖队列。
  3. `restore` 在传入 `client_id` 时会 best-effort 获取 owner，前端恢复后再进入编辑会显式 `lease acquire`；不传 `client_id` 的纯 API 恢复不占租约（与决策 3 的旧调用兼容规则一致）。
  4. 前端 SSE 忽略自身 origin 依赖 `client_id` 在请求体/查询参数中传递；不传 `client_id` 的旧调用保存 origin 记为 `"agent"`，会在其他客户端触发同步/冲突刷新（符合“其他 actor”语义）。
  5. 文本/Office 大文件阈值（2 MiB/8 MiB）为本次拍定的实现值，已写入 controller 常量；后续可做成用户设置。
  6. 保存失败自动重试只针对网络/5xx 类非结构化错误，且最多 1 次（2s）；重试由 controller 记录 `autoRetry` 计数，手动保存重置。
- **P2 入口**：`DocumentStore` 已预留 `Actor` 元数据、staged op log、`DocumentNotice` 事件与 `DocumentSnapshot.staged_ops/view_revision/disk_revision/size`；`Workspace::open` 可注入 `DocumentStore`，工具层按决策 9 在构造工具注册表时注入 `Arc<DocumentStore>` 即可实现 `doc_*` 工具、write/edit/office 已打开路径默认拒绝、checkpoint 接入与 `ws.edits` 替换；不要触碰未提交的 `crates/core/src/runtime/*`、`crates/core/src/session/mod.rs`、`crates/server/src/storage/`，需要上下文字段时优先走注入/task-local。

### P2：Agent 协同（文档工具、默认拒绝、op/actor/turn 与 checkpoint） ✅ 已落地（2026-12-28）

**目标**：Agent 能通过文档工具读写同一 DocumentSession；已打开的文档默认拒绝绕过会话的 write/edit/office run/pack；op 记录 actor/turn 并接入 checkpoint/变更视图。

**涉及文件 / 设计**：
- 新增工具模块（建议 `crates/core/src/tools/documents.rs` 或每个工具单独文件），在 `crates/core/src/tools/mod.rs` 注册；名称与方案对齐：`doc_open/doc_list/doc_read/doc_apply/doc_save/doc_save_as/doc_reload`（是否暴露 `doc_discard/doc_resolve` 见开放问题 6）。
  - 工具 `access()` 复用 `scheduling::file_access(&json!({"path":...}))`，返回 `Access::File`（与 edit/write 一致，`edit.rs:50-52`、`scheduling.rs:446-473`）。
  - 关键架构：工具在 `crates/core`，DocumentStore 若在 `crates/workspace`，需通过 task-local / 构造时注入 `Arc<DocumentStore>` 给工具注册表（`tools/mod.rs:295-318` 的注册点）；若放 server 侧则需服务接口注入。**先做最小可注入设计，避免全局静态**。
- 拒绝策略：在 `write/edit`（`crates/core/src/tools/write.rs`、`edit.rs`）和 `office` 的 `run/pack`（`office_author/mod.rs:236-263`）执行前查询 DocumentStore 是否有该路径打开/被 lease 持有（或存在未保存 dirty 会话）：若是，返回可操作错误（提示用 `doc_apply/doc_save` 或先关闭文档）；headless/无会话时保持现状，保证现有测试不回归。`bash` 不拦截但文档保存前会因 revision 变化进入 Conflict（需在文档中说明）。
- `DocOp` 元数据：每个 op 带 `op_id`（幂等去重）、`base_revision`、`actor`（`user` / `agent + task_id + turn`）、`timestamp`；DocumentSession 记录最近 op log（P2 可先内存 + 持久化到草稿/日志，完整替换 `ws.edits` 放 P3）。工具调用路径通过 task-local 或 server 中间件拿 task/turn/actor；注意当前未提交的 runtime/session 改动，避免在 `crates/core/src/session/mod.rs` 上产生冲突。
- checkpoint 接入：
  - `doc_apply`/`doc_save` 实际改盘（或首次 staged op）时调用现有 `checkpoint::before_change(path)` 与 `checkpoint::after_change(path, bytes)`（`checkpoint.rs:27-49`），让 `/changes`、`review_turns`、`rewind` 视图看到文档变化；若需要 op 级 actor 记录，在 `FileHistory`/session 持久化里新增字段（注意 `checkpoints.json` 有 `VERSION: 1` 兼容，`checkpoint.rs:22-25`），或单独 doc op log 与 checkpoint 关联 turn id。
  - `changes()`/`diff()`（`workspace.rs:449-517`）改为从 DocumentStore/op log 读 editor 跟踪，替换 `ws.edits` 50 上限；保留响应字段 `tracked/recent/turns` 兼容前端（`packages/sdk/src/workspace.ts:9-11`）。
- 测试：新增 Agent 工具测试（可用 `tests/session-tools.test.mjs` 风格或 Rust 单测 + 集成）：`doc_open` → `doc_apply` → `doc_save` 生效且 `/changes` 显示 editor；打开会话时 `write/edit` 该路径报错、其他路径仍可写；`doc_apply` 的 op_id 重放幂等；`task` checkpoint 包含文档修改且 `diff` 可取原始/当前；并发 Agent + 用户 op 串行且 Conflict 正确触发；`office run/pack` 对打开文档默认拒绝且 `verify/render` 只读仍可用。
- 桌面代理无需新增（工具走 `/api/tasks/...` 现有通道），但若新增文档相关 HTTP 调用需同步白名单。

**验收标准**：
- Agent 能完成一次 doc 打开/读取/修改/保存闭环；`doc_list` 返回当前打开的会话与 revision；`doc_save_as` 通过 `files::validate` 且不覆盖既有文件。
- 已打开文档被 `write/edit/office run/pack` 目标时默认拒绝（错误信息明确指向 doc 工具），关闭会话后恢复原行为；现有 `office_author` 测试全部通过。
- op log 含 actor/turn 且持久化；`changes`/`diff` 对 editor 修改不再受 50 文件上限，任务 checkpoint 与 rewind 行为有测试覆盖。

**P2 实际实现与进度（2026-12-28）**：

- **7 个工具（`crates/core/src/tools/documents.rs`，注册函数 `documents::register`）**：
  - `doc_open` `{path}`：打开或加入同一会话，返回 `doc_id/format/disk_revision/view_revision/dirty` 及内容或块摘要；docm/xlsm/pptm/odt 等只读格式返回 `unsupported_format`（400）。access 为 `Access::File(path)`。
  - `doc_list` `{}`（`read_only`）：返回当前会话摘要数组 `{documents:[...]}`（doc_id、path、format、revisions、dirty、save_state、owner、staged_ops 数）。
  - `doc_read` `{doc_id, offset?, limit?}`（`read_only`）：返回文本视图（1-based 行）或 Office 块视图（0-based 块，默认 200）与 `staged_ops`（含 `op_id/base_revision/actor/timestamp/kind`）。
  - `doc_apply` `{doc_id, base_revision, ops:[{op_id?, base_revision?, kind, text?, edits?}]}`：`kind` 仅 `replace_text`（`text`）与 `replace_office_blocks`（`edits:[{id,text}]`，公式单元格保持只读）；多 op 按顺序逐条提交（**非原子事务**，见风险 2）；返回快照 + `staged_ops`/`ops_submitted`；缺省 `op_id` 由工具生成 `doc-<token>-<index>`；成功暂存且 dirty 时调 `checkpoint::before_change`。
  - `doc_save` `{doc_id, view_revision?}`：落盘；冲突返回结构化 `code:"conflict"`（含 `base_revision/disk_revision`）；保存前 dirty 时 `before_change`，成功后读取磁盘字节调 `after_change`。
  - `doc_save_as` `{doc_id, path}`：仅工作区内相对路径、不覆盖已有文件（`code:"exists"`）；旧会话关闭、新路径成为新 `doc_id` 会话；`before_change(target)` + `after_change`。
  - `doc_reload` `{doc_id}`：丢弃 staged ops 并重读磁盘，返回重新打开结果。
  - 不暴露 `doc_discard`/`doc_resolve`（按决策 6）。
- **写路径守卫**：
  - `write`（`crates/core/src/tools/write.rs`）与 `edit`（`edit.rs`）在写盘前调用 `DocumentStore::check_direct_write`；`office` 的 `run`（带 `output_path`）与 `pack`（`output_path`）同样调用（`office_author/mod.rs`）；`verify/render/unpack` 等只读流程不拦截仍可用。
  - `check_direct_write` 将路径（相对/绝对/canonicalize 父目录）归一为工作区相对路径并派生 `doc_id`，只要会话存在（无论 clean/dirty、无论是否持有 lease）即拒绝，错误信息提示改用 `doc_read/doc_apply/doc_save/doc_save_as/doc_reload` 或请用户关闭文档；工作区外或未打开路径放行。关闭会话后恢复原行为（Rust 测试覆盖）。
  - `bash`/MCP/外部编辑器写盘不拦截，靠文档 `disk_revision` 校验进入 Conflict 兜底；watcher 会把 dirty 会话标为冲突。
- **工具注册表注入（决策 9）**：
  - `ToolRegistry::set_documents(Arc<DocumentStore>)`（`crates/core/src/tools/mod.rs`）：保存 store、用带 store 版本重建 `edit/write/office`、调用 `documents::register` 注册 7 个工具，并在存在时重建 `code` 工具；`track_files`/多模态切换重建工具时沿用已注入的 store。
  - 装配点：`crates/server/src/web/mod.rs:261` 在 `Workspace::open` 之后调用 `setup.tools.set_documents(ws.documents.clone())`；未注入的注册表（`ToolRegistry::with_defaults`、headless/CLI）不注册 `doc_*`，`edit/write/office` 无守卫，行为与原先一致（有单测）。
- **`POST /documents/{doc}/close` 与代理白名单**：
  - 路由（`crates/server/src/web/workspace.rs`，`document_close`）：`DocumentStore::close` 要求会话 clean（dirty 返回 409 `unsaved_changes`），成功后移除会话并清理对应草稿，返回被关闭会话快照；SDK 增加 `closeDocument(docId)`；agent E2E 用它清理 `doc_save_as` 产生的会话。
  - 桌面代理 `apps/desktop/main/proxyRules.ts`：GET 放行 `documents|documents/drafts` 等，POST 放行 `documents/{doc}/(ops|save|reload|resolve|discard|close|restore|lease)`；无 PUT/PATCH/DELETE 文档分支。`tests/documents.test.mjs` 白名单用例逐项断言（含 PATCH/PUT/DELETE 与 `..` 拒绝）。
- **actor / task / turn / timestamp**：
  - `ActorContext { task: Option<u64>, turn: Option<String> }` + `tokio::task_local! ACTOR` + `actor_scope()`（`crates/core/src/tools/documents.rs`）；`crates/server/src/web/tasks.rs:1950-1954` 在 turn 运行 future 外层以 `task = Some(task.id)`、`turn = "turn-{meta.turns}"` 进入作用域。
  - 作用域外调用 `current_actor()` 退化为 `Actor::Agent { task: None, turn: None }`；Web/用户操作仍为 `Actor::User`。未改动 `crates/core/src/runtime/*`、`crates/core/src/session/mod.rs`、`crates/server/src/storage/`。
  - `DocOp.timestamp` 由 `DocumentStore::apply` 在 0 时填 `now_ms()`；草稿信封与 `doc_read` 的 `staged_ops` 均带 actor/timestamp。
- **op_id 幂等（`seen_ops`）**：
  - `DocumentSession.seen_ops: HashSet<String>` 与 `staged_ops` 双查：重复 `op_id` 直接跳过并返回当前快照（`view_revision` 不变）；`apply` 在会话内存状态复制上校验全部 op 后一次提交（单次调用内失败不留半更新），成功暂存后同步写草稿。
  - `seen_ops` 在 reload/保存完成（staged 清空）/discard/close 时清空；草稿恢复时由草稿 `staged_ops` 重建。属于会话内存级幂等，不是跨保存的持久 op log（见风险 3）。
- **checkpoint 与 changes/diff**：
  - `doc_apply`（dirty 时）、`doc_save`（保存前 dirty 时）、`doc_save_as` 接入 `checkpoint::before_change`；`doc_save`/`doc_save_as` 成功后 `after_change`，`/rewind` 与 turn review 可看到文档修改。
  - `DocumentStore` 自带 editor 变更记录 `edits`（`record_editor_change`，首份先验快照、2 MiB 上限、**无 50 路径上限**），Web 保存（`ws.edits` 双写处）、doc save/save_as/overwrite 均写入；`changes()` 合并 `ws.edits` 与 `documents.editor_changes()`；`diff()` 依次回退 task checkpoint 原始版本 → `ws.edits` → `documents.editor_original()`。`ws.edits` 50 路径上限逻辑保留（兼容期）。
- **新增 E2E 测试**：
  - `tests/agent-documents.test.mjs`（1 个用例，120s）：脚本化 mock 模型驱动真实桌面端任务全程调用工具，覆盖 7 个工具存在且无 `doc_discard/doc_resolve`、`write/edit/office run/office pack` 对已打开路径被拒并给出 doc 指引、`doc_apply` 记录 `actor.type=="agent"` + `task` 数字 + `turn` + `timestamp>0`、重放 `op_id` 保持 `view_revision`、`doc_save` 落盘、`doc_save_as` 对已存在文件返回 `exists` 且成功另存不覆盖、`doc_list` 仅剩新路径、`/changes` 标 editor、`/files/diff` 可出 diff、`POST /documents/{doc}/close` 后列表清空；已加入 `package.json` 的 `test:desktop` 串行列表。
- **验证结果（均已实测通过，本次收尾未重跑）**：
  - `cargo test -p harness-workspace --offline`：51 passed；`cargo test -p harness-core --offline`：92 passed（含 `documents.rs` 4 个工具单测）；`cargo test -p harness --offline`：28 passed。
  - `pnpm build:ui`：通过。
  - `node --test --test-concurrency=1 tests/documents.test.mjs tests/agent-documents.test.mjs`：6 passed（documents 5 + agent-documents 1）。
  - `node --test --test-concurrency=1 tests/office-edit.test.mjs tests/workspace.test.mjs`：2 passed；`node --test tests/office.test.mjs`：3 passed。

**P2 验收对照**：

| 验收标准 | 结果 | 证据 |
|---|---|---|
| Agent 完成 `doc_open→doc_read→doc_apply→doc_save` 闭环；`doc_list` 返回会话与 revision | ✅ | `tests/agent-documents.test.mjs` + `documents.rs` 单测 `registers_seven_tools_and_run_flow_records_actor_and_saves` |
| `doc_save_as` 走 `files::validate` 且不覆盖既有文件 | ✅ | E2E 断言 `existing.txt` 返回 `exists`、内容未被改；`copy.txt` 成为新会话 |
| 已打开文档被 `write/edit/office run/pack` 拒绝且提示指向 `doc_*`；关闭会话后恢复原行为 | ✅ | `documents.rs` 单测 `write_edit_and_office_run_pack_are_refused_for_open_documents` + E2E；`verify/render/unpack` 未加守卫 |
| 无注入时工具不出现、原有写入行为不变 | ✅ | `documents.rs` 单测 `without_document_store_tools_are_absent_and_writes_still_work`；`harness`/`harness-core` 全量测试通过 |
| `doc_apply` 记录 actor（agent+task+turn）/timestamp 且 `op_id` 重放幂等 | ✅ | E2E 断言 actor/task/turn/timestamp 与重放不变 revision；`documents/mod.rs` 单测覆盖幂等与 20 op 保序 |
| checkpoint / `/changes` / `/files/diff` 反映文档修改 | ✅ | E2E 断言 `tracked` 为 editor 且 diff 含 `-hello/+agent text`；`documents/mod.rs` 单测 `editor_changes_record_original_for_changes_and_diff` |
| 只读格式（docm 等）被拒；Office 块流正常 | ✅ | `documents.rs` 单测 `office_blocks_flow_and_read_only_format_errors` |
| 桌面代理白名单同步、无 PATCH/PUT | ✅ | `tests/documents.test.mjs` 首个白名单用例（含 `close/restore/lease`） |
| 现有测试不回归、`pnpm build:ui` 通过 | ✅ | 见上方验证结果 |

**P2 已知偏差 / 风险与 P3 建议**：

1. **`ws.edits` 50 路径上限仍保留且双写**：`workspace.rs` 仍维护 `ws.edits`（`edits.len() < 50` 才记录）并同步写 `DocumentStore::edits`；`changes()/diff()` 二者合并读取，因此 editor 变更不再受 50 限制，但旧 Map 仍占用且为重复存储。P3：删除 `ws.edits` 与双写，仅保留 `DocumentStore`（或持久 op log）来源。
2. **`doc_apply` 多 op 非原子**：工具把 `ops` 逐条调用 `store.apply`（每条独立加锁、校验 base_revision、同步写草稿）；中途某条失败时，之前成功的 op 已留在会话并 dirty，工具只返回错误、不附带快照；调用方需 `doc_read` 查看实际状态或 `doc_reload` 回退。P3 可把多 op 作为单事务在 store 层一次校验并提交。
3. **op log 未持久化为长期日志**：目前只有“暂存草稿内的 staged ops（`~/.harness/document-drafts/`）+ 内存 `seen_ops`”；保存成功后 staged/seen 清空，无成功 op 的历史记录，故 `op_id` 幂等只在未保存的暂存期内有效，跨保存重放会被当成新 op。P3：持久 op log（建议与 checkpoint/artifacts 存储对齐）并替换 `ws.edits` 及内存编辑记录。
4. **actor task/turn 获取边界**：仅 `tasks.rs` 的 turn future（含该 future 内同步/直接 await 的工具调用、以及 `code` 工具内顺序执行的子工具）能拿到 `task`/`turn`；若工具在未继承 task-local 的新 tokio task、独立子代理运行器或 headless/CLI 进程里执行，`actor` 会退化为 `Agent{task:None, turn:None}`。未触碰 runtime/session/storage 以避免冲突；P3 如需子代理/CLI 也带 task/turn，需在子运行入口显式包 `actor_scope`。
5. **跨进程 lease 不共享（P1 已知）**：lease 存在各后端进程内存，两个独立桌面窗口/后端进程互不可见；仍靠磁盘 revision 与 Conflict 兜底。P3 可引入文件锁或共享后端。
6. **rewind 不重建会话**：`/rewind` 只恢复磁盘字节/checkpoint，不更新内存文档会话；rewind 后会话的 `disk_revision` 与磁盘不一致，watcher 会把 clean 会话 `reset_from_disk`、dirty 会话置 Conflict，随后需 `doc_reload` 或处理冲突（按决策 7）。P3 若要 rewind 直接重放/回滚会话，需 op log 支撑。
7. **`bash`/MCP/外部写不拦截**：绕过守卫直接改盘，靠 watcher 置 Conflict 与保存时 revision 校验兜底；守卫只覆盖 `write`/`edit`/`office run/pack`。
8. **`doc_apply` 的 checkpoint 时机**：`before_change` 在暂存成功且 dirty 后调用（而非首次写入磁盘前）；因 `FileHistory::keep` 对同一 turn 只记第一份原始字节，正常仍记录的是改盘前内容，但若同一 turn 内先暂存后外部改写磁盘再保存，checkpoint 记录的是首次暂存时的磁盘版本。P3 可与 op 级日志一起把 checkpoint 绑定到“首次改动前”。
9. **`doc_save_as` 改变 `doc_id` 且旧会话不保留**：新路径按哈希派生新 `doc_id`，旧路径会话关闭；如需“另存副本但继续编辑原会话”不属于当前语义。
10. **`close` 拒绝 dirty 会话**：无 `doc_discard` 工具，agent 想关闭 dirty 会话需先 `doc_reload` 丢弃或 `doc_save`/`doc_save_as`；该限制与决策 6（不暴露 discard）一致，但需在提示语/文档中保持说明。

### P3 稳定性收尾（文档会话层）✅ 已落地（2026-12-28）

> 范围：仅做 P2 遗留的稳定性收尾；**不做**富编辑/语义 Office 操作（SetFormula、插入/删除段落表格、OOXML 保真增强等），这些仍按下文 P3 富编辑条目留待后续。未触碰未提交的 `crates/core/src/runtime/*`、`crates/core/src/session/mod.rs`、`crates/server/src/storage/`。

**1. `doc_apply` 多 op 原子校验与提交**
- `DocumentStore::apply` 先在会话状态副本上完成整批 ops 的校验与变换（op_id 非空、重复 op_id 幂等跳过、base_revision、格式/只读、Office 块定位与 zip/大小校验），全部成功后才一次性提交 `view/view_revision/staged_ops/seen_ops/dirty/save_state`、草稿、op log 与 owner 续期；任一失败直接返回结构化错误，会话、草稿、op log、view_revision 均不变。
- 幂等与 base_revision 兼容：已在 `seen_ops`/暂存`staged_ops`/持久 op log（含已保存 op）中的 op_id 一律跳过且不校验 base_revision（重放全部见过的 op 幂等成功）；混合新 op 仍校验，且新 op 之前失败会回滚整批。`base_revision` 为空字符串表示“串联本批上一条 op 的实际 revision”（供 `doc_apply` 工具省略逐 op base 时使用），提交时回填实际 base_revision。
- 工具 `crates/core/src/tools/documents.rs` 的 `doc_apply` 改为一次 `store.apply(doc_id, ops, None)` 提交整批（不再逐条调用），首个 op 默认使用工具级 `base_revision`，后续缺省逐 op base 串联；server `POST /documents/{doc}/ops` 仍将整批 ops 交给同一个 `apply` 事务。

**2. 持久 op 历史与跨保存/跨重启幂等**
- 新增 `crates/workspace/src/documents/oplog.rs`，布局 `~/.harness/document-ops/<workspace_id>/<doc_id>.json`（`Workspace::open(home)` 传入 `home.join("document-ops").join(&files.id)`，不进工作区）。
- 信封：紧凑 JSON `{version, doc_id, path, updated_at, ops:[{op_id, base_revision, actor, timestamp, saved, summary}]}`；`actor` 保留 user/agent(task,turn)，`summary` 仅存有界摘要（replace_text 的字符数 + 80 字符预览；replace_office_blocks 的编辑数 + 前 12 个 id；总长 ≤240 字符），不存全文，避免撑大 8 MiB 草稿上限。草稿仍只保存当前未保存的 staged ops 与基线。
- 上限/权限/裁剪：目录 0700、文件 0600（临时文件 + fsync + 原子 rename）；单文档 ≤500 条且序列化 ≤1 MiB（按追加顺序/最旧丢弃，保留最新），每工作区 ≤256 份 op log，TTL 30 天（与草稿一致），`with_oplog`/写入时裁剪过期/损坏/超量文件；损坏文件读取按空日志忽略、下次写入覆盖。
- 生命周期：apply 成功追加新 op（saved=false）；save/overwrite/save_as 成功把已提交 op 标 saved=true 且**保留历史、不清空 seen_ops**；reload 丢弃未保存 op（保留已保存历史并据此恢复 seen_ops）；discard / 删除 / 移动（`forget_path`）清理对应 op log（`remove_draft` 清理孤儿草稿时一并清理）；`close` 保留历史；`restore_draft` 将草稿 ops 合并写入 op log；`open` 新会话/干净重开/外部同步时从 op log 恢复 `seen_ops`，因此重启后与跨保存的同一 `op_id` 重放保持幂等。
- 已知限制：两个独立进程同时写同一文档的 op log 是最后写入者覆盖（与草稿一致）；跨进程 lease 通常避免 UI 双写，但 agent/无 lease 写入并发时 op log 可能只保留一方事件，磁盘写入仍由 revision 冲突保护。op log 最多 500 条后最旧 op_id 会被裁剪，超出窗口的极旧 op_id 不再幂等。

**3. 移除 `ws.edits` 50 路径上限**
- 删除 `Workspace.edits` 字段、双写与 `changes()/diff()` 中对它的读取；editor 变更统一由 `DocumentStore::record_editor_change` 的内存 `EditorEdits` 提供（`crates/server/src/web/workspace.rs` 的 `files/content`、`files/office-edit`、doc save/overwrite/save_as 都写入）。
- 内存上限：最多跟踪 512 个路径（超出按路径字典序淘汰最旧 key 的基线）；每个路径仅保留首份 ≤2 MiB 的原文基线，总基线预算 64 MiB，超出预算的路径仍保留在 `editor_changes()`（`/changes` 的 `tracked: {path:"editor"}`）但 `editor_original()` 为空（`diff` 回退逻辑可用性降级）。响应字段 `tracked/recent/turns` 形状不变；>50 个文件经文档保存后仍正确跟踪并可取原始基线。持久化只存 op log 元数据，不持久化大原文基线。

**4. 跨进程文件级 owner lease**
- 新增 `crates/workspace/src/documents/leases.rs`，布局 `~/.harness/document-leases/<workspace_id>/<doc_id>.json`（`Workspace::open(home)` 传入 `home.join("document-leases").join(&files.id)`），文件 0600、目录 0700，临时文件 + fsync + 原子 rename；内容 `{version, doc_id, client_id, expires_at}`；TTL 30s、心跳 10s 与既有常量一致。
- 启用 lease 文件时它是跨进程/跨窗口的唯一真源：`open/list/snapshot/lease/apply/save/reload/discard/resolve` 均读取最新文件（`snapshot` 刷新 owner 以返回 `read_only`）；`acquire/renew/takeover` 写入文件，`release` 仅在当前 owner 匹配时删除文件；`acquire` 遇到其他活跃 owner 返回 409 `lease_conflict`，`takeover` 直接覆盖；过期、损坏、缺失或读写出错均按无 lease 处理（下次 acquire 覆盖），读/写失败**不会阻塞编辑或保存**（降级为无文件 lease/进程内镜像），保证同机单用户场景稳定。两个独立后端进程/窗口打开同一文档现在能看到对方 owner 并只读/接管。lease 文件额外记录写入方后端 `pid`：读取时若该进程已退出（`kill(pid, 0)` 为 ESRCH）立即视为陈旧忽略，因此桌面端退出/崩溃后重启无需等 30s TTL 即可接管。
- 未配置 lease 根的 `DocumentStore`（headless/Rust 单测）继续使用进程内 owner 逻辑；移动/删除时清理对应 lease 文件。**限制**：同一时刻并发 acquire 是读后原子写覆盖（last-writer-wins），没有跨进程互斥锁，属单机单用户的可接受简单方案；agent 仍不占 lease，靠 base_revision 冲突兜底。

**5. actor/turn 与其它**
- 低优先的 actor/turn 可选补齐未做：子代理/独立任务/CLI 在 task-local 作用域外仍为 `Agent{task:None, turn:None}`；未触碰被禁止的 runtime/session/storage 文件，记录为已知限制。
- `rewind` 不重建会话、`bash`/MCP/外部写入不拦截、`close` 拒绝 dirty 会话等 P2 已知限制维持不变。

**新增/扩展测试**
- Rust：`p3_tests`（`crates/workspace/src/documents/p3_tests.rs`）覆盖多 op 原子失败回滚与混合重放校验、op log 重启/跨保存幂等与 reload/discard、60 文件 editor 跟踪与 diff 基线、双 store 共享 lease 文件/只读/冲突/接管/过期/损坏恢复、lease IO 失败降级；`oplog.rs` 覆盖 0600、损坏覆盖、条目/字节/工作区数量/TTL 裁剪、摘要有界；`leases.rs` 覆盖 0600/过期/损坏；`crates/core/src/tools/documents.rs` 新增 `doc_apply` 批量原子与缺省 base 串联测试。
- Node E2E `tests/documents.test.mjs` 增补：HTTP 多 op 原子失败不留 staged/草稿/op log；op log 文件 0600；保存后 op log 保留且跨保存重放 op_id 幂等。

### P3（富编辑，未做）：语义 Office 操作、保真、op log 与版本/交付解耦

**目标**：从“文本块替换”升级到真正的语义文档编辑与长期版本管理，同时保持不可变交付快照与工作文档分离。

**涉及文件 / 工作项**：
- Office 语义操作扩展（在文档模块内实现，不再扩大 `office_edit::Edit` 的隐式语义）：
  - XLSX：`SetCell`（数值/字符串/布尔）、`SetFormula`（需处理 `<f>`、缓存 `<v>`、`calcChain`/共享公式、sheetDimension、共享字符串或 inlineStr 策略；当前公式只读需放开并加严格校验，`office_edit.rs:138-145`），可复用/参考 `office_author` 的 verify/recalc 能力（`crates/core/src/tools/office_author/mod.rs` 的 `verify/recalc/render`）。
  - DOCX/PPTX：插入/删除段落、表格单元格更新、run 保留格式；明确不支持的结构降级只读。块定位改为稳定标识（而非遍历 id），与 P0/P1 的 base_revision+locator 一致。
  - 格式范围决策：是否支持 docm/xlsm/pptm/odt（当前仅 docx/xlsx/pptx，`office_edit.rs:68-73`；Preview 可预览扩展名更多，`Preview.tsx:13-14`）。
  - 写回 zip 时保留变更条目原压缩方式/时间戳（或显式统一并验证可打开），继续 `raw_copy_file` 未改条目（`office_edit.rs:255-264`）；每次写回后跑 OOXML 校验（可调用现有 verify）与 ZIP 安全复检。
- 版本与交付：
  - 用持久化 op log + checkpoint 基线替代 `ws.edits` 50 上限临时方案（`workspace.rs:32, 275-277`）；持久化格式可参考 `artifacts.rs` 的 SQLite（`data.db`）或独立 JSON/日志，需评估 location、迁移、与 `~/.harness/file-history` 的一致性。
  - `artifact_publish`（`artifacts.rs:133-185, 254-289`）保持“不可变交付快照”，与工作文档分离；文档保存不自动发布，发布仍取当前磁盘字节并版本递增。
  - 若引入“打开会话/草稿”的长期存储，设计跨重启恢复与清理策略；与 `~/harness/file-history` 的 checkpoint 数据关系明确（op log 记录语义操作，checkpoint 负责 rewind 字节基线）。
- 前端富编辑：视需求增加表格/公式/幻灯片编辑控件；共享 controller 暴露 op 类型；保持与单纯文本视图兼容；大文档分页/虚拟化（现有 OfficeEditor 100 条分页，`OfficeEditor.tsx:7, 49-84`）。
- 测试：SetFormula 等语义操作的单测 + OOXML 打开校验（LibreOffice 或现有 verify/render 工具）；zip 保真测试（未改条目字节/压缩属性、变更条目可打开）；op log 重放/幂等/迁移测试；大量编辑（>50 文件/文档）后 `/changes` 与 `diff` 仍正确；回归 `tests/office.test.mjs`、`tests/office-edit.test.mjs`。

**验收标准**：
- `SetFormula`、表格单元格/段落级操作通过 `doc_apply` 生效并由 OOXML 校验/渲染验证；不支持的结构返回明确只读错误而非破坏文件。
- 未改 zip 条目字节与元数据保留；变更条目写回后 zip 安全检查与 XML 解析通过。
- 同一文档多轮 op 重放（同 op_id 幂等）与跨重启恢复通过；`ws.edits` 50 上限逻辑可删除，Changes/Diff 依赖 op log + checkpoint 仍工作。
- `artifact_publish` 仍生成独立不可变版本且不引用/修改工作文档会话草稿。

### P4a（已完成，2026-12-28）：富编辑语义 Office 操作与 OOXML 保真

> 范围：在 P0–P3（会话/保存/冲突/草稿/op log/lease/原子批量）之上落地可扩展的语义 Office 操作与 OOXML 保真；**不做前端富编辑 UI/撤销重做**（留 P4b），可编辑格式仍为 Text + docx/xlsx/pptx（docm/xlsm/pptm/odt 等继续只读拒绝）。核心实现新增 `crates/workspace/src/documents/office_ops.rs`，扩展 `office.rs`、`mod.rs`、`oplog.rs`、`crates/core/src/tools/documents.rs`、`packages/sdk/src/workspace.ts`、`crates/core/src/prompt/system.md`；未触碰未提交的 `crates/core/src/runtime/*`、`crates/core/src/session/mod.rs`、`crates/server/src/storage/`。

**1. 新增语义 DocOp 与字段 schema**

所有 op 仍使用 `{kind, op_id, base_revision, actor, timestamp, ...}` 信封，JSON `kind` 为 snake_case；旧 `replace_text` / `replace_office_blocks` 保持原有语义与兼容。新增（`DocOpKind`）：

| kind | 格式 | 字段 | 行为 |
| --- | --- | --- | --- |
| `set_cell` | xlsx | `sheet`, `cell`, `value` | `sheet` 为工作表名或 1-based storage 编号；`cell` 为 A1（可带 `$`，上限 XFD1048576）；`value` 为 JSON 字符串/数字/布尔。字符串写 `inlineStr`（不修改 `sharedStrings.xml`）；数字/布尔写类型属性（`t="b"` 用 1/0）与 `<v>`。目标单元格不存在时按列序插入当前 row（row 不存在则按行序创建，保持 `r` 属性升序）；`<dimension>` 按现有范围扩展（缺失时只写目标 ref）。覆盖单元格保留除 `t` 外的原属性（如样式 `s`），清除原有公式与缓存并按新值重建内容；受保护工作表（存在 `sheetProtection`）返回 `read_only`。 |
| `set_formula` | xlsx | `sheet`, `cell`, `formula` | `formula` 可带或不带前导 `=`，写入 `<f>` 不带 `=`。拒绝控制字符、超 8 KiB、空公式、未闭合引号/括号、尾随二元运算符；格式校验失败 `invalid_input`，共享/数组/数据表公式（`f@t` 为 `shared`/`array`/`dataTable`）返回 `unsupported`。清除目标单元格过期的 `<v>` 与 `t` 字符串类型、保留 `s` 与 `extLst`；在 `xl/workbook.xml` 的 `<calcPr>` 设置 `fullCalcOnLoad="1"`（缺省则创建，位于 `<extLst>` 之前；缺少 `workbook.xml` 时跳过）。受保护工作表 `read_only`。 |
| `insert_paragraph` | docx | `after_block_id?` / `before_block_id?`, `text`, `style?` | 二选一定位到稳定段落 `block_id`（也可传兼容的 numeric id）；新段落插入为同一父级（body/`w:tc`/`sdtContent` 等）的兄弟节点，保留 `<w:sectPr>` 位置。生成合法 `<w:p>`，文本转义、换行转 `<w:br/>`、`<w:t xml:space="preserve">`；`style` 仅接受 `[A-Za-z0-9_-]{1,128}`，`Normal`/省略不写 `pPr`，其余写 `<w:pStyle w:val="..."/>`。 |
| `delete_paragraph`（别名 `delete_block`） | docx | `block_id` | 只删除段落块；禁止删除包含 `<w:sectPr>`、body 最后一个段落或表格单元格最后一段（返回 `invalid_input`/保护性错误）；找不到 `block_id` 返回结构化错误。 |
| `set_paragraph_style` | docx | `block_id`, `style` | 设置/更新 `<w:pPr><w:pStyle w:val="..."/>`；风格名同 insert 校验（不与 `styles.xml` 做存在性强校验，由 Word/LibreOffice 按默认样式回退）。 |
| `set_run_format` | docx | `block_id`, `bold?`, `italic?`, `underline?`, `color?` | 对段落内文本 run 应用/更新 `<w:rPr>`：`<w:b/>`、`<w:i/>`、`<w:u w:val="single"/>`（`underline` 为 bool 或样式字符串，`false`/`"none"` 移除）、`<w:color w:val="RRGGBB|auto"/>`。重建/合并 rPr 子元素时按 WordprocessingML schema 顺序（`rStyle, rFonts, b, bCs, i, iCs, ... strike, color, spacing, sz, szCs, u`）并保留未知子项，避免 Word 修复提示。 |
| `set_table_cell` | docx | `table`, `row`, `col`, `text` | 0-based 表/行/列索引；替换该单元格全部段落，保留首段 `pPr` 与首个 run `rPr`，写入合法 `<w:p>/<w:r>/<w:t>`（换行转 `<w:br/>`）。找不到结构返回结构化错误（`invalid_input`/`unsupported`），不破坏文件。 |
| `set_shape_text` | pptx | `slide`, `shape?` / `shape_id?`, `text` | `slide` 为 1-based slide 文件编号（`ppt/slides/slideN.xml`，与 snapshot `block.slide` 一致）；`shape` 为 `cNvPr name`，`shape_id` 为 `cNvPr id`（都提供时须同时匹配）。保留 `txBody` 属性/`bodyPr`/`lstStyle` 及首段 `pPr`、首 run `rPr`；文本按 `
` 拆成多个 `<a:p>`（DrawingML 前缀从原文/命名空间解析，不误用 `p:`），转义特殊字符；形状缺 `txBody` 返回 `unsupported`，形状/幻灯片不存在返回结构化错误。 |

**稳定定位符规则**
- 旧块字段（`id/label/text/editable/table`）全部保留；新增可选字段（`skip_serializing_if none`）：`block_id/style/sheet/sheet_index/cell/formula/slide/shape/shape_id/table_ref`，旧客户端忽略即可。
- XLSX：`sheet`（名称）+ `cell`（A1），snapshot 同时提供 `sheet_index` 与 `formula`（公式单元格 `text` 为 `=...` 且 `formula` 给出无 `=` 原文）；布尔显示 `true/false`。
- DOCX：`docx_block_ids` 优先使用 `w14:paraId`（`p-<paraId 小写>`），否则对仅含 `<w:t>` 的段落内容取 SHA-256 前 12 位（`p-<hash>`），重复内容追加 `-2`、`-3`…；表格段落同样生成 `block_id` 并带 `table_ref {table,row,col}`（0-based）。旧 numeric id 仍可定位以兼容既有调用。`style` 取自 `pPr/pStyle`。
- PPTX：`slide` 为 1-based 文件编号，`shape`/`shape_id` 来自 `p:cNvPr` 的 name/id；snapshot 每形状一个 block。

**2. 公式重算/缓存策略**
- apply 时不内联调用 LibreOffice：`crates/workspace` 不能依赖 `crates/core` 的 `office_author` verify/recalc helper（依赖方向限制），因此采用“清除过期缓存 + workbook `<calcPr fullCalcOnLoad="1">`”策略，保证 Excel/LibreOffice 打开即全量重算并写入正确缓存。
- 已知限制：`xl/calcChain.xml` 不清理/不重建（公式变更后旧 calcChain 可能保留；Excel/LibreOffice 会忽略或提示重建，已实测 LibreOffice 可正常打开并重算）；shared/array/dataTable 公式单元格拒绝编辑（避免破坏共享组）；在本会话保存后、用纯 XML 读取器读取缓存 `<v>` 前，新公式无缓存值（符合不写错误缓存的目标）；缺少 `workbook.xml` 的非常规包跳过 calcPr 写入。
- 验证：`p4_tests.rs` 的 `libreoffice_opens_and_recalculates_generated_documents` 在系统存在 `soffice`（/opt/homebrew/bin 或 /Applications/LibreOffice）时实际用 headless LibreOffice 打开生成文件：xlsx 中 `=SUM(A1,B1)`（或等价夹具）重算为预期值 13，docx/pptx 经转换打开成功；无 `soffice` 时该测试跳过（不伪装通过）。

**3. OOXML 保真、校验与错误语义**
- 所有变换在内存字节副本上进行：先 `zip_guard::validate_zip` 输入校验；只解析/修改必需部件（16 MiB XML 预算沿用），用最小范围 splice（重叠/越界/字符边界检查后再次 roxmltree parse 校验）；写回时未改条目继续 `raw_copy_file`（字节不变），变更条目用 `file.options()` 保留压缩方式/时间戳等元数据；对每个变更 XML 做 well-formed 解析，输出后再跑 `zip_guard::validate_zip` 复检；任一步失败返回结构化 `DocError` 且不改会话/磁盘。
- 批量原子性沿用 P3：一批 op 在会话状态副本上依次变换，任一 op 失败整批不提交（文件/草稿/op log 不变）；`base_revision`、`op_id` 幂等、锁顺序（scheduler `Access::File` → per-doc 锁）与保存原子写均不变。
- `DocError` 新增 `Unsupported`（code `unsupported`，HTTP 400）用于结构不支持；受保护/只读返回既有 `read_only`；非法字段/地址/公式返回 `invalid_input`；格式不匹配返回 `invalid_input`。文本上限沿用 1 MiB，公式上限 8 KiB，样式名 ≤128 字符。
- 写回后结构保持：docx `sectPr` 位置不被破坏；xlsx `workbook.xml`/`sheetData`/`dimension` 合法；pptx slide XML 关系/命名正确；`[Content_Types].xml`、rels 等未修改部件原样复制。

**4. 接口/工具/类型同步**
- `POST /documents/{doc}/ops` 与 `DocumentStore::apply` 直接接受新 op；`crates/core/src/tools/documents.rs` 的 `doc_apply` 增加全部新参数字段、校验、description/input_schema 说明与 `open_result` 新 block 字段预览；`oplog.rs::summarize` 适配新 op 摘要。
- `packages/sdk/src/workspace.ts` 同步 `DocumentBlock`（新可选字段）、`DocumentTableRef`、`DocumentSheet`、`DocumentCellValue`、`DocumentOp`（新 op 与 `timestamp?`）；`apps/web` 现有 UI 未重做但类型检查/`pnpm build:ui` 通过；`crates/core/src/prompt/system.md` 的 Open documents 段补充新语义 op 与原子说明（skills 顶部已有指向 `doc_apply` 的提示，未冗长改写）。

**5. 测试与验收对照**
- Rust 新增 `crates/workspace/src/documents/p4_tests.rs`：xlsx `set_cell`（字符串/数字/布尔、XML 转义、inlineStr 不改 sharedStrings、插入新行/新单元格顺序、dimension 扩展、受保护 sheet `read_only`、非法地址/缺 sheet/格式不匹配、zip 未改条目字节与已改条目压缩保持）；xlsx `set_formula`（清旧缓存与 `t="str"`、保留 `s`、设置/创建 calcPr 且位于 extLst 前、拒绝 shared 公式 `unsupported`、非法公式 `invalid_input`、超长公式）；docx（稳定 `block_id`/paraId/hash/重复后缀、insert after/before、样式与转义/换行、sectPr 保留、set_paragraph_style、set_run_format rPr 顺序/保留 rFonts 与 color、table cell 编辑、删除保护边界、缺失 block_id 错误、未改 styles.xml 字节与压缩保持）；pptx（shape 文本、多段换行、特殊字符转义、保留首段 pPr/run rPr 与 DrawingML 命名空间、按 shape_id 定位、形状缺失错误、关系保留）；多 op 原子失败整批不提交文件不变；写回后 zip guard + XML 解析；真实 LibreOffice 打开/重算测试。
- 核心工具测试新增 `doc_apply_supports_semantic_office_ops_and_reports_block_locators`；E2E `tests/documents.test.mjs` 新增 “P4a semantic Office ops” 用例：经 HTTP `/ops` 批量应用 xlsx `set_formula`/`set_cell`、docx 插入/格式化/删除、pptx `set_shape_text` → save → python3 zipfile/ElementTree 断言 XML 结构、转义、旧缓存清除、calcPr、sectPr 与段落数。
- 回归：既有 `replace_text`/`replace_office_blocks`/P0–P3 测试全过（见各验证命令结果）。

**6. 已知限制与后续（P4b 入口）**
- 未实现 `delete_slide`/`duplicate_slide`：需同步维护 `presentation.xml sldIdLst`、slide rels、`[Content_Types].xml`、notes/媒体引用，风险高；本阶段明确不做，保留 `set_shape_text` 与既有文本替换稳定能力，后续若做需单项评审并配 LibreOffice/PowerPoint 打开校验。
- 不做内联公式重算/不清理 calcChain（见上）；`set_cell` 覆盖原公式会替换为值；xlsx 缺失 dimension 时只写目标单元格范围；docx 样式名不与 styles.xml 存在性交叉校验；`set_run_format` 仅基础 b/i/u/color；表格行/列增删、合并单元格、图片/图表等富操作未做（需定位模型扩展，返回 `unsupported` 而非破坏）。
- 非常规 OOXML（无 `r` 属性的 row/cell、无 `sheetData`、缺失 txBody、缺命名空间前缀）返回 `unsupported`/`invalid_input`；大文档仍受 16 MiB XML 预算限制。
- **P4b 前端建议**：复用现有 `/documents/{doc}/ops` 与 SDK 新类型扩展编辑控件：xlsx 单元格/公式编辑器（显示 `sheet/cell/formula`，保存后提示依赖重算）；docx 段落块选中 + 插入/删除/样式/加粗斜体下划线颜色工具栏 + 表格单元格编辑（按 `block_id`/`table_ref`）；pptx 形状文本面板（按 `slide`/`shape`）；基于 `view_revision` 的撤销/重做（客户端重放或服务端 checkpoint）、大文档虚拟化（现有 100 条分页可保留初版）、冲突/草稿恢复提示沿用 P1 交互；不改变现有自动保存/冲突/受保护只读状态展示。

### P4b（已完成，2026-12-28）：前端富编辑体验

> 范围：把 P4a 语义 Office 操作接入侧栏编辑 UI（`apps/web/src/workspace/OfficeEditor.tsx`、新增 `officeRich.ts`（该文件与其旧富文本辅助已于 2026-12-30 清理中删除）、扩展 `documents.ts` / `panel.css` / `Preview.tsx`、SDK 类型），复用 `/documents/{doc}/ops` 与现有自动保存/串行队列/冲突/草稿恢复；不做后端重写，仅在 `crates/workspace/src/documents/office.rs` 给 snapshot `Block` 增加可选只读字段 `bold/italic/underline/color`（docx 段落内 run 的统一格式，缺省省略）用于工具栏回显，后端校验与写入仍走 P4a op。

**1. 功能清单**
- **XLSX**：按工作表标签分组切换（`sheet` / `sheet_index`）；单元格表显示 `cell`、公式标识与公式预览（`formula`）；值输入支持显式类型选择器（自动（数字/文本）、文本、数字、布尔）——自动仅把合法数字转为 number，文本/数字/布尔显式绕过误判；公式单元格默认锁定显示，点击“编辑公式”后可编辑（可带/不带 `=`，保存前做非空、长度、控制字符、括号/引号平衡基础校验）；可在值/公式模式间切换；受保护/只读单元格标出“只读/受保护”但仍允许尝试，由服务端 `read_only` 拒绝并保留输入；修改经 `set_cell` / `set_formula` 入队，自动保存沿用 1200ms debounce 与串行队列。
- **DOCX**：段落列表显示稳定 `block_id`、`style` 与当前 run 格式摘要（加粗/斜体/下划线/颜色），样式下拉（Normal/Heading1/Heading2 及当前自定义样式）；上方/下方插入段落（表单选择样式+输入文本，提交 `insert_paragraph`）；删除段落（确认后 `delete_paragraph`，后端拒绝必需结构时展示错误且保留段落）；`set_paragraph_style`；加粗/斜体/下划线切换按钮与颜色选择/清除（`set_run_format`，点击即时合并当前待发送状态，保存后以服务端返回 snapshot 的 `bold/italic/underline/color` 为准）；表格按 `table_ref` 分组以表格展示并用 `set_table_cell` 编辑；正文段落文本仍走稳定 `block_id` 解析后的 `replace_office_blocks` 兼容路径；无 `block_id` 的旧数据保留兼容文本框。
- **PPTX**：按 `slide` 标签分组；同一形状的多段文本聚合成单个多行输入（`set_shape_text` 保存为多个 DrawingML 段落），显示形状名 `shape` 与 `shape_id`；无文本形状不在 snapshot 中，界面说明不可编辑；缺少 `cNvPr` 标识的包保留“兼容文本编辑”兜底（旧的 `replace_office_blocks` 路径）。
- **编辑体验**：顶部状态标签（已同步/未保存/保存中/已保存/冲突/保存失败）、自动保存开关、手动保存按钮与 Ctrl/Cmd+S、放弃未保存修改的“重新加载”（带确认，调用 `reloadDocument` 清空本地草稿与暂存）；统一错误条与字段内错误（`role="alert"`）；无效/被拒绝的输入保留 draft 并阻止手动保存覆盖磁盘（“有 N 处输入未通过校验或未被服务端接受，草稿已保留”）；保存前内容不丢，IME 组合期间同时暂停 apply 与 autosave 定时器；xlsx/docx 每页 100 条分页，pptx 按幻灯片切换，所有 draft/类型/模式/待发送 op 存于 per-doc zustand entry，切换工作表/幻灯片/段落保持；`Preview` 对 docm/xlsm/pptm/odt 等只读格式给出只读提示。

**2. 数据流与稳定性约定**
- `DocEntry` 新增 `pendingOps`（按 UI key 替换的语义 op 队列，发送时填 `base_revision: ""` 由服务端批内链式版本、每次单 op 请求避免一个非法字段阻塞其他字段）、`docEdits`（按稳定 `block_id` 的 DOCX 段落文本）、`drafts` / `fieldErrors` / `cellTypes` / `cellModes`；成功响应后仅清除仍是发送时值的 draft 并保留等待期间的新输入；`hasPendingWork` 与 `hasLocalChanges` 分离，保存前先 flush 语义 op 再 flush 文本/兼容编辑，任何残留 draft 都阻止保存旧视图、不清空输入。
- 错误码统一映射（`describeDocumentError`）：`invalid_input`→校验失败、`read_only`→只读、`unsupported_format`→只读格式、`unsupported`→结构不支持、`too_large`→文件过大、`conflict`→冲突、`revision_mismatch`→版本变化、`lease_conflict`→另一窗口编辑、`not_found`/`exists`/`unsaved_changes` 中文说明；冲突/租约/版本错误仍走原有暂停自动保存与只读/接管流程；语义拒绝只移除待发送 op、保留 draft 与字段错误，不触发无限重试。
- 既有 P0–P4a 兼容：自动保存（文本 600ms / Office 1200ms、IME 暂停、失败重试、冲突暂停、大文件阈值）、ConflictBar（reload/overwrite/save_as）、恢复草稿、SSE 同 origin 过滤、lease 只读/接管、7 个 Agent 工具、写路径守卫、代理白名单、旧 `/files/*` 与 `replace_text`/`replace_office_blocks` 全部保留；`tests/office-edit.test.mjs`、`deliveries.test.mjs` 依赖的 `.office-fields textarea` 顺序保持兼容（xlsx 公式单元格初始只读，docx 段落首个 textarea 为正文，pptx 无形状标识兜底仍为兼容 textarea）。

**3. 限制与未做项**
- **未实现文档级客户端撤销/重做**：语义 op 与 `replace_office_blocks` 混合、结构操作会改变 `block_id`/`table_ref`，基于 `view_revision` 的可靠重放需要服务端 checkpoint/历史栈，当前不做半成品；仅保留输入框原生文本撤销/重做与“重新加载（放弃未保存）”。后续若做建议在文档会话增加由服务端校验的 checkpoint/undo API。
- xlsx 不在前端内联重算公式（保存后提示由 Excel/LibreOffice 全量重算；`calcChain` 限制同 P4a）；公式单元格切换为值后 `set_cell` 会覆盖原公式；受保护/只读工作表不做前端禁用，而是由服务端拒绝并展示只读错误以保留用户输入。
- DOCX 插入段落表单为显式提交（“在上方/在下方插入段落”）；未提交的插入文本不属于文档草稿，保存按钮不会隐式插入。空文本段落不提交（前端提示先输入内容，因 snapshot 仅暴露含文本 run 的段落）。
- DOCX 样式名仍由后端按标识符校验，不检查 `styles.xml` 是否存在；`set_run_format` 仅 b/i/u/color；表格增删行列/合并单元格、图片/图表、PPTX 增删/复制幻灯片仍不支持（同 P4a 限制）。PPTX 形状列表仅覆盖含文本形状；同一形状内多个段落前端聚合并以 `set_shape_text` 整体替换（保留首段 pPr/run rPr 由后端处理）。
- 大文档仅做 100 条分页 + 受控草稿，未做窗口化虚拟滚动；服务端 16 MiB XML 预算与大文件 8 MiB 暂停自动保存提示保持不变。

**4. 验证结果（2026-12-28 实际运行）**
- `pnpm build:ui`：通过（@harness/web + @harness/desktop tsc）。
- `cargo build -p harness --offline`：通过。
- `cargo test -p harness-workspace --offline`：69 passed / 0 failed。
- `cargo test -p harness-core --offline`：99 passed / 0 failed。
- `cargo test -p harness --offline`：32 passed / 0 failed。
- `node --test --test-concurrency=1 tests/office-rich-edit.test.mjs`（新增，已加入 `package.json` `test:desktop`）：3 passed / 0 failed——XLSX 非法公式/只读工作表不丢输入且不写磁盘、公式与类型写回 XML `<f>`/`calcPr fullCalcOnLoad`、DOCX 样式/加粗斜体颜色/插入/删除/表格写入 XML 合法且拒绝删除唯一段落、PPTX 形状多行文本自动保存与幻灯片切换。
- `node --test --test-concurrency=1 tests/documents.test.mjs tests/agent-documents.test.mjs`：7 passed / 0 failed。
- `node --test --test-concurrency=1 tests/office-edit.test.mjs tests/workspace.test.mjs`：2 passed / 0 failed。
- `node --test --test-concurrency=1 tests/deliveries.test.mjs tests/office.test.mjs`：6 passed / 0 failed。
- 已知 `tests/streaming.test.mjs` 纯 node 不可运行，未作为回归项。

---

## 6. 测试与验证入口（供各阶段复用）

- Rust 单测/集成：`cargo test -p harness --offline`、`cargo test -p harness-core --offline`（工作区 crate 若新增测试需对应 `cargo test -p harness-workspace --offline`，先核对 Cargo 成员配置）。
- 前端构建：`pnpm build:ui`（同时类型检查 `@harness/sdk`、`@harness/web`、`@harness/desktop`）。
- Office 专项：`pnpm test:office`（`cargo build -p harness && node --test tests/office.test.mjs`）。
- 桌面端到端：`pnpm build && node --test --test-concurrency=1 tests/desktop.test.mjs tests/commands.test.mjs tests/code-mode.test.mjs tests/workspace.test.mjs tests/deliveries.test.mjs tests/office-edit.test.mjs tests/browser.test.mjs ...`（完整列表见 `package.json` 的 `test:desktop`）；新增的 `tests/documents.test.mjs` 与 `tests/agent-documents.test.mjs` 均已加入该串行列表。
- 现有相关夹具：`tests/office-edit.test.mjs:8-62`（python3 zipfile 生成 docx/xlsx/pptx 测试文件 + Playwright 操作侧栏编辑与保存）；`tests/workspace.test.mjs`（文件/保存/事件相关，需确认其覆盖点）。
- 注意纯 node 运行部分 streaming 测试的限制（历史经验）；涉及 React 组件/桌面代理的验证优先走 `test:desktop`。

---

## 7. 需要用户决策的开放问题

1. **代码落点**：`crates/workspace/src/documents/`、全新 crate，还是 `crates/server/src/web/documents/`？P0 还要决定 `office_edit.rs` 的纯 OOXML 逻辑是否从 server 模块上移到 workspace crate（目前它 `use super::*` 依赖 server，且 `crates/workspace` 是否合适放 Office/zip 依赖与 SQLite 需要确认 Cargo 配置）。倾向：领域类型/会话/锁/保存协议放 `crates/workspace`（无 server 依赖），Office/zip 实现可先从 server 迁移为可复用模块；草稿持久化由 server 传入 home 目录。
2. **doc_id 与路径生命周期**：`doc_id` 用规范化路径哈希还是稳定随机 id？文档在会话打开期间被 `files/move` 移动、被删除、被重命名时，session 是失效、跟随（保留 doc_id 更新 path）还是新建？规范化路径是否要处理大小写/符号链接（`files::open` 已 canonicalize 根，但子路径 `validate` 不允许 `..` 与 `.`，`files.rs:37-49`）。
3. **owner lease 的语义与范围**：lease 是仅用于 UI/Agent 提示并发编辑，还是强制禁止其他人/Agent 修改？本机单用户多窗口/多标签共享同一 server 时，lease 归属“浏览器标签/SSE 连接”还是“当前用户”？心跳超时（建议 10–15s？）与接管时未保存草稿/冲突如何处理？是否需要支持“只读查看者”不拿 lease？
4. **自动保存策略**：是否默认开启自动保存（文本 600ms、Office 1–1.5s）？用户是否可以关闭或改为仅手动？自动保存失败/冲突时 UI 提示与重试策略；Office 大文件（32MiB 上限）自动保存重写 zip 的开销是否可接受（是否需要仅当有 staged_op 才保存）。
5. **冲突解决细节**：
   - `overwrite` 生成“冲突副本”的命名规则与位置（同目录 `name (conflict ...).ext`？副本是用户草稿还是磁盘当前版的备份？覆盖后原文件是草稿版，副本保存磁盘外部版本还是反之？）。
   - `save_as` 是仅工作区相对路径（受 `files::validate` 与 32MiB 限制）还是也允许桌面“另存为”到任意位置？`reload` 是否二次确认丢弃草稿？`discard` 是否同时清理 `~/.harness/` 草稿？
   - 409 响应契约和错误码（是否统一所有文件保存/PUT，旧的 `files/content` 是否也改为 409 并更新前端/SDK/测试）。
6. **Agent 工具集合与拒绝范围**：
   - 是否完全按方案实现 7 个工具（`doc_open/doc_list/doc_read/doc_apply/doc_save/doc_save_as/doc_reload`），是否还需 `doc_discard/doc_resolve`？工具授权/权限模式（只读/自动批准）如何与现有 permissions 集成？
   - “write/edit/office run/pack 对已打开文档默认拒绝”是否包括仅查看（未 dirty、未拿 lease）的文档？`bash`/MCP/外部程序写盘不拦截但会触发 Conflict 是否可接受？是否需要环境变量/用户设置允许覆盖？
7. **op 持久化与 checkpoint/版本的关系**：op log 存储位置（`~/.harness/file-history/<session>` 内、`~/.harness/artifacts/data.db` 同库还是独立 SQLite/JSON）？actor/turn 如何从 task 传入工具（尤其当前 runtime/session 有未提交重构）？`rewind` 对文档会话是回滚磁盘字节、重建会话，还是仅提示重载？`ws.edits` 50 上限的删除时机与旧 Changes/Diff 兼容期。
8. **格式与富编辑范围**：P1/P3 是否只支持 `docx/xlsx/pptx`，还是承诺 `Preview.tsx:13-14` 列出的 docm/xlsm/pptm/odt？`SetFormula` 是否需要重算缓存值（依赖 LibreOffice 或 `office_author` 的 verify/recalc runtime，可能较重）；是否需要插入/删除段落、表格行、图片等富操作，还是仅单元格与文本。
9. **DocumentService 如何被 Agent 工具访问**：工具注册在 `crates/core`（`tools/mod.rs:295-318`），DocumentStore 在 workspace 或 server；是否接受 task-local / 运行时注入（需要少量改动 runtime/session 上下文）？这会影响与当前未提交 `crates/core/src/runtime/*` 重构的合并顺序。
10. **SSE 事件契约**：新增 `workspace.document_*` 事件还是复用 `workspace.file_changed` 附加 doc 字段？事件是否要带单调序号/事件版本以支持断线增量重放？`workspace.reset` 后客户端是否重拉全部打开文档（可能内容较大）？与 `main.tsx:933-954` 的 200ms invalidate 策略如何共存（是否关闭 file query 自动刷新正在编辑的文档）。
11. **桌面代理方法**：新文档 API 是否只用 GET/POST（避免给 `main.ts` 增加 PATCH 分支）？`save_as`/`resolve` 若走 POST body 是否需要在白名单中按路径正则精确放行；是否同时补桌面代理单测（`tests/desktop.test.mjs`）。
12. **草稿持久化容量与清理**：`~/.harness/` 下恢复草稿保留多久、单文档/总空间上限、workspace 删除时是否清理、是否加密/权限要求；是否要支持跨重启自动恢复并提示用户，而不是静默重放 op。

---

## 8. 决策记录（已拍板）

> 状态（2026-12-28）：第 7 节开放问题 1–12 均已由协调者按下列决策关闭并执行（P0/P1/P2 已落地；P3 项留待后续阶段），无需再等待用户决策。

以下 12 项由用户授权协调者决定，作为后续 P0–P3 的统一契约；开放问题 1–12 全部按此关闭（编号与第 7 节一一对应）。

1. **代码落点（解决开放问题 1）**：文档领域层放 `crates/workspace/src/documents/`（Session/Store/DocOp/DocError/保存事务/zip 校验，无 server/web 依赖）；原 `crates/server/src/web/office_edit.rs` 的纯 OOXML 编辑逻辑下沉到 `documents/office.rs`，server 的 `office_edit.rs` 保留为薄兼容再导出层。按需给 `crates/workspace/Cargo.toml` 增加 zip/roxmltree 等依赖（同时显式依赖 flate2 以启用 workspace 默认压缩后端，Cargo.lock 正常更新）。
2. **doc_id 与路径生命周期（解决开放问题 2）**：`doc_id` 由 `workspace_id` + 经 `files::validate` 规范化的相对路径确定性派生（`sha256(workspace_id + "\0" + path)` 截断 32 位十六进制），跨重启稳定；`..`/`.`/重复斜杠/绝对路径由 `files::validate` 拒绝。打开期间文件被 move/delete：dirty 会话拒绝（HTTP 409，先 save/discard），clean 会话自动关闭失效；不做路径跟随。
3. **owner lease（解决开放问题 3）**：每文档最多一个 UI owner `{client_id, expires_at}`，TTL 30s、客户端心跳 10s；其他窗口只读（snapshot `read_only: true`，写操作 409 `lease_conflict`）可接管；过期后允许接管；带 `client_id` 的 open/ops/save/reload/discard/resolve 刷新租约；不传 `client_id` 的旧/内部调用不强制租约。Agent 不占 UI lease，靠 `base_revision` 乐观冲突。P0 已落结构 + 获取/续期/释放/过期；心跳路由与前端接入留 P1。
4. **自动保存（解决开放问题 4）**：默认开启，仅在有 staged ops 且非 Conflict 时触发；文本 600ms、Office 1200ms 去抖；IME composition 期间暂停；手动保存立即触发；失败自动重试最多 1 次；冲突即暂停自动保存直到处理；超大文件不自动保存（提示手动）。P0 不实现，P1 实现。
5. **冲突解决（解决开放问题 5）**：所有文件/文档保存冲突统一 HTTP 409，JSON `{error, code:"conflict", doc_id, base_revision, disk_revision}`；可读 `error` 保留“磁盘文件已更新”子串以兼容旧测试，但逻辑一律按结构化类型/错误码判断，不做文案匹配。`reload` 丢草稿重读磁盘（UI 二次确认）；`discard` 清空草稿（恢复会话基线、不写盘）；`overwrite` 先把当前磁盘外部版本原子备份为同目录 `name.conflict-YYYYMMDD-HHMMSS.ext`（冲突时追加 `-1`… 后缀，create-only 不覆盖），再把草稿写回原路径，响应带 `conflict_copy`；`save_as` 仅工作区内相对路径，复用 `files::validate` 与原子写，不覆盖已有文件（已存在返回 409 `exists`），成功后旧会话关闭并打开新路径会话。P0 已实现 reload/discard/resolve(reload|overwrite|save_as)。
6. **Agent 工具（解决开放问题 6）**：P2 实现 7 个工具 `doc_open/doc_list/doc_read/doc_apply/doc_save/doc_save_as/doc_reload`，不提供 `doc_discard/doc_resolve`；`write/edit/office run(写 output_path)/office pack` 对任何已打开路径（无论 dirty）默认拒绝并提示改用 `doc_*`；`bash`/外部不拦截，靠 revision 冲突兜底；权限沿用现有 permissions；无打开文档时行为不变。
7. **op 持久化与 checkpoint（解决开放问题 7）**：op 记录 `op_id/base_revision/actor(user|agent+task+turn)/timestamp`；恢复草稿持久化到 `~/.harness/document-drafts/<workspace_id>/`（不进工作区）；`doc_apply/doc_save` 实际改盘时调用现有 checkpoint before/after；`ws.edits` 兼容期保留双写；rewind 不自动重建会话，靠 `disk_revision` 变化进入 Conflict；actor/turn 通过注入/task-local 获取，避免触碰未提交的 runtime/storage 文件。P0 先落 `Actor` 元数据与内存 staged ops（op_id 幂等）。
8. **格式范围（解决开放问题 8）**：可编辑 = Text + docx/xlsx/pptx；docm/xlsm/pptm/odt（及 ods/odp）只读预览，文档会话 open 返回 400 `unsupported_format`；SetFormula 与富操作放 P3（公式单元格保持只读）。
9. **DocumentStore 注入（解决开放问题 9）**：不做全局静态；P2 在构造工具注册表/上下文时注入 `Arc<DocumentStore>`，无注入时优雅降级为原行为。
10. **SSE 契约（解决开放问题 10）**：P1 复用 workspace `/events`，新增 `workspace.document_changed`/`workspace.document_conflict`，带 `doc_id/view_revision/disk_revision/origin`；保留 `workspace.file_changed`；`workspace.reset` 后重拉打开文档快照；watcher 同路径 300–500ms 稳定期；前端忽略自身 origin 事件。
11. **桌面代理（解决开放问题 11）**：新文档 API 只用 GET/POST：GET `/documents?path=...`（及无 path 列会话）；POST `/documents/{doc}/ops|save|reload|resolve|discard`，`save_as` 也走 POST `resolve`，不引入 PATCH；已同步 `apps/desktop/main/main.ts` 白名单（抽到 `proxyRules.ts` 并补单测/代理 e2e 测试）。
12. **草稿容量与清理（解决开放问题 12）**：`~/.harness/document-drafts/<workspace_id>/`，0600 权限；每工作区最多 64 份、单份上限 8MiB（Office 存压缩基线快照+ops），超出按最旧裁剪；成功保存/discard/工作区删除时清理；TTL 30 天；启动扫描可恢复草稿并提示用户恢复，不静默重放；磁盘 revision 变化则进入 Conflict。P0 不实现草稿持久化，P1 实现。
