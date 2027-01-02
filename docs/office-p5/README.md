# Harness Office 第二阶段 P5（发布、兼容、离线部署与回滚）

本目录只追加 P5 说明；P0 基线（`docs/office-p0/`，含 `acceptance.md` 与 `generated/`）及 P1–P4 文档保持原样。
P5 目标：逐格式逐能力开关、发布快照与质量报告绑定、格式级/会话级回滚与故障恢复、离线构建/安装清单、样本池接入发布前检查、前端可见状态。

## 1 逐格式、逐能力开关

### 1.1 开关模型

能力（`docs/office-p5/switches.example.json` 可作配置示例）：

| 能力 | 含义 | 默认 | 说明 |
|---|---|---|---|
| `read` | 读取/露出文件内容（`/files/content` 等） | enabled | 设为 `disabled` 时拒绝读取该格式文件内容 |
| `preview` | 预览（画布、XLSX/DOCX 只读视图、PPT 诊断使用的视图、PDF 排版） | enabled | 设为 `disabled` 时预览/视图接口返回只读原因 |
| `edit` | 编辑与旧 Rust 写入路径 | enabled | 设为 `disabled` 时该格式只读（只读查看 + 只读导出保留）；写入/提交/事务被拒绝 |
| `writeback` | 新受限 Node 引擎写回路径 | **trial（内部试用）** | 默认不自动启用；`enabled` 时新会话默认使用 Node（若运行时存在），`disabled` 时保留旧 Rust 路径 |
| `audit` | PPTX 诊断（`/documents/diagnose`） | enabled | `disabled` 时诊断返回只读原因 |
| `create` | 新建/生成（`office` 工具的 `run`/`pack` 新建输出） | enabled | 目标文件不存在且为 `disabled` 时拒绝新建 |

状态：`enabled`（已启用）、`disabled`（停用）、`trial`（内部试用）。所有开关带 `source` 与管理员可读 `reason`。

### 1.2 解析优先级（高 → 低，每次检查实时读取）

1. `HARNESS_OFFICE_SWITCHES`：JSON 对象或 JSON 文件路径，如
   `{"pptx":{"writeback":"enabled"},"xlsx":{"edit":"disabled"}}`
2. `HARNESS_OFFICE_SWITCH_<FORMAT>_<CAP>`：如 `HARNESS_OFFICE_SWITCH_PPTX_WRITEBACK=enabled`、
   `HARNESS_OFFICE_SWITCH_DOCX_EDIT=disabled`
3. `HARNESS_OFFICE_CAPABILITIES`：内联 JSON 或文件路径（同 1 的对象形状）
4. 配置文件：桌面工作区使用 `<harness home>/office-capabilities.json`（环境变量
   `HARNESS_OFFICE_CAPABILITIES_FILE` 可改写）；核心 `office` 工具用 `~/.harness/office-capabilities.json`

未知格式/能力/状态不会启用任何东西，只记录到 `matrix.faults`（fail-closed 到安全默认）。

### 1.3 开关如何影响后端能力协商（不只是隐藏按钮）

- `crates/workspace/src/documents/rollout.rs`（新）解析开关并生成 `EffectiveSwitches`；
  未知格式/能力/状态不会启用任何东西，只记录到 `matrix.faults`（fail-closed 到安全默认）。
- `capabilities.rs`：`capabilities_with(format, backend, switches, trial)` 按开关过滤 `allowed_ops`
  （`edit=disabled` 或后端被停用时 `allowed_ops` 为空，`unsupported_ops` 给出开关原因）；
  `Capabilities.switches` 附带开关摘要；`DocumentStore::inspect_doc/inspect_session`、
  `DocumentSnapshot`、`InspectResult` 都带 `switches`（含 `source`/`reason`/`rollback_available`）。
- 写入路径门禁：`apply`（旧 `/ops`）、`prepare_candidate`、`commit_candidate`、`save`、
  `overwrite`、`save_as`、`resolve`、`set_backend` 都检查开关并返回管理员可读原因；
  `edit=disabled` 时 `read_only=true` 且 `read_only_reason.code="switch_disabled"`。
- 读取/预览门禁：`read` 关闭 → `open` 及 `/files/content`（`workspace.rs::read`）拒绝；
  `preview` 关闭 → `diagnostic_view`/`view_source_for`/`presentation_view` 拒绝只读视图；
  `audit` 关闭 → `diagnostic_view` 拒绝诊断；`read_block_reason` 单独返回给上层。
- 旧 Rust 路径保留：`edit` 默认 enabled；`writeback` 默认 `trial`，因此默认行为与 P1–P4 一致
  （新会话默认 Rust；`POST /documents/{doc}/backend {"backend":"node"}` 就是 `trial` 的显式会话级开启）。
  `writeback=enabled` 且 Node 运行时存在时，新会话默认锁定 Node；运行时缺失时
  `EffectiveSwitches` 明确标注“安全降级为旧 Rust 路径”。
- `set_backend`：同会话写入后端仍不可切（P1 语义，已有修改/待确认候选/版本历史时拒绝）；
  解释追加开关校验（`writeback=disabled` 时拒绝 Node；`edit=disabled` 时拒绝切到 Rust）。
- 核心 `office` 工具（`crates/core/src/tools/office_author/mod.rs`）：`run`/`pack` 受 `edit`
  与 `create` 门禁，`verify` 受 `audit`，`render` 受 `preview`。

### 1.4 管理 API（只读状态 + 修改）

| 路由 | 说明 |
|---|---|
| `GET /api/workspaces/{id}/documents/status` | 完整状态：每格式 `EffectiveSwitches`、开关矩阵（含 `source`/`reason`/`faults`）、Node 运行时可用性、回滚日志、升级/降级兼容说明 |
| `GET /api/workspaces/{id}/documents/switches` | 同上（只读别名） |
| `POST /api/workspaces/{id}/documents/switches` | `{format, capability, state?: enabled|disabled|trial, enabled?: bool, remove?: bool}`；原子写入配置文件；环境变量仍会覆盖并返回 `source` |

权限：沿用 `crates/server/src/web/mod.rs` 的本地 API 守卫（token、`Origin: app://harness`、POST 需 `X-Harness`）；
`apps/desktop/main/proxyRules.ts` 已允许 `documents/status`、`documents/switches` 与 `documents/{doc}/rollback`。

## 2 发布快照与原子发布/保存

- `crates/server/src/web/artifacts.rs`：
  - `Artifact` 新增 `sha256`、`report_sha256`、`quality`、`read_only`、`source_revision`、
    `office_verified`（恒为 `false`，真实 Office 未验证不会被推断为已验证）、`proof_read_only`（恒为 `true`）。
  - `Archive::publish_with(path, title, session_id, run_id, PublishOptions{title, revision, report})`：
    一次读取字节 → 计算 SHA-256 → 若传了 `revision`（期望文件版本）必须与当前磁盘摘要一致；
    若传了质量/诊断 `report`：`stale:true` 拒绝，`report.revision` 非空且不等于文件摘要拒绝；
    报告摘要（SHA-256）与摘要摘要（schema/revision/summary）与快照一起存储。
  - `Archive::snapshot(id)` 读取时重新校验 SHA-256，不一致拒绝（损坏/篡改不会静默提供）。
  - `Archive::verify(id)` 同时校验快照摘要与绑定报告摘要；`GET /artifacts/{id}/verify`。
  - `Archive::save_snapshot_as(id, path)` 原子（create-only，不覆盖既有文件）把只读快照另存为
    工作区新文件；`POST /artifacts/{id}/save-as`；不修改原件。
  - `GET /artifacts/revisions?path=` 列出同一路径的历史快照（只读），`apps/desktop/main/proxyRules.ts`
    已放行。
  - `POST /artifacts` 支持 `revision` 与 `report` 字段；返回带有摘要绑定的不可变快照。
  - 只读快照不变：快照字节存在私有 `Files` 存储，无修改入口；编辑交付物只能“编辑当前原件”
    （`Preview` / `ArtifactCard` 的“编辑原件”）或“另存历史版本”。
- 原件保存：沿用 P1 `DocumentStore::save` 的磁盘摘要校验 + 原子替换（sibling temp + fsync + rename）；
  外部修改返回 `conflict` 并保留草稿，不静默覆盖；现有版本历史/草稿/快照引用回收（`prune_versions`）保持正确。
- 前端：
  - `Preview` 顶部显示每格式开关/只读/降级/回滚状态；`edit=false` 时不显示“编辑”入口并显示
    “写回停用（只读查看）”；运行时缺失显示“受限 Node 运行时缺失，已安全降级旧 Rust 路径”。
  - `ArtifactCard` 菜单新增“校验快照”和“另存历史版本”（`ws.verifyArtifact` / `ws.saveArtifactAs`）。
- SDK（`packages/sdk/src/workspace.ts`）：`publish(path, task, {revision, report})`、`verifyArtifact`、
  `saveArtifactAs`、`officeStatus`、`setOfficeSwitch`、`rollbackDocument`、`rollbackFormat` 以及
  `OfficeSwitch`/`OfficeEffectiveSwitches`/`OfficeRollbackOutcome` 等类型。

## 3 回滚与故障恢复

- 会话级：`DocumentStore::rollback_session(doc_id)`（`POST /documents/{doc}/rollback`）：
  - 活跃会话（有未保存修改、staged ops 或待确认候选）**拒绝切换**：先固化当前草稿（写入已验证的
    draft，包含 view bytes/版本历史/后端），返回 `refused_active:true` 与恢复提示，不改变写入器；
  - 当前已是旧 Rust 后端：直接返回无需回滚；
  - 若当前视图快照摘要/可读性校验失败：原件不动，先写恢复副本（`*.recovery-<UTC时间>.<ext>`），
    返回失败与 `recovery_copy`；
  - 旧 Rust 路径被开关停用时拒绝并提示；
  - 通过后：固化草稿（含版本历史/失败时保留原草稿）→ 校验磁盘原件可读 → 以旧 Rust 后端重开会话
    （保留版本历史/操作日志）；不回写磁盘原件。
- 按格式：`DocumentStore::rollback_format(format)`（`POST /documents/rollback`）：
  - 在配置文件中把该格式 `writeback` 写为 `disabled`（环境变量仍覆盖并明确报告）；
  - 对该格式所有打开会话逐一执行会话级回滚（活跃会话拒绝并固化草稿）；
  - 返回逐会话结果、`recovery_hint` 与持久化回滚记录。
- 回滚日志：`RollbackLog`（`p5.rs`）——工作区级 JSON（`<harness home>/document-rollbacks/<workspace_id>/<workspace_id>.json`，
  最多 200 条，0300/原子写），随 `workspace.rs` 的 `Workspace::open` 挂载；`office_status` 返回。
- 恢复副本（`p5.rs::write_recovery_copy`）：
  - `restore_draft` 在草稿基线/视图摘要校验失败或解析失败时不再只报错：保留原件不动，先写
    `<stem>.recovery-<UTCstamp>.<ext>` 恢复副本，错误信息带上副本路径；
  - `rollback_session` / `resolve` 失败路径同样保留原件与恢复副本；
  - 原有 `overwrite` 的冲突副本（`*.conflict-*.ext`）保留。
- 升级/降级日志兼容：`p5::compatibility_note()`（随 `office_status` 返回）说明旧 P1–P4 草稿
  （v1/v2 信封，字段全部 `#[serde(default)]`）、操作日志（`OpLogFile` v1）与 `TxnState`
  （无 `backend` 默认 rust）在升级后按原字段读取；降级时先固化草稿、验证可读、再以旧 Rust 后端重开。

## 4 离线构建与安装清单

- 三通道构建入口（已有，P5 未改上游包/构建脚本）：
  - `tools/pptx/build.mjs` → `genoffice.cjs` + `genoffice.NOTICE` + 手写 `slides.cjs`
  - `tools/xlsx/build.mjs` → `xlsx_gateway.cjs` + `xlsx_gateway.NOTICE` + 手写 `xlsx.cjs`
  - `tools/docx/build.mjs` → `docx_engine.cjs` + `docx_engine.NOTICE` + 手写 `docx.cjs`
  三者都固定 GenOffice 提交 `690a9710a6edd97536476c8cb89598fdbc6caa80`，由 `include_str!` 嵌入
  Rust binary；运行时只加载内嵌 bundle，不从 npm/私有源拉包。
- 新清单入口：
  - 运行时（Rust）：`harness office manifest`（`runtime::kit_manifest()`，供 `manage` CLI 调用）返回
    schema、harness 版本、GenOffice 固定提交/许可证、每个内嵌文件的字节数/SHA-256/NOTICE 标记、
    运行时 npm 抓取=false、安全降级说明；`runtime::verify_kit()` 校验物化 kit 与嵌入清单一致
    （缺失/不匹配只报告，不联网）。
  - 发布前（Node）：`node scripts/office-p5/release-check.mjs [--format pptx|xlsx|docx] [--out path] [--no-write]`
    离线生成 `docs/office-p5/generated/release-manifest.json`：每格式版本/摘要/NOTICE/构建入口与
    lockfile 仅解析到 `registry.npmjs.org`（无私有源）；`pnpm-lock.yaml` 只出现 npmjs 主机；
    交叉核对 P0 构建清单的固定提交；记录 P0+P5 样本池与“真实 Office 未验证”状态。
- `office` 工具新增 `action:"manifest"`（返回嵌入清单 + 物化 kit 校验 `verify_kit`）；
  `harness office manifest` CLI 同样输出。
- 现有打包流程（`scripts/build-app.mjs`、`scripts/install_app.py`）已补齐 Office 发布资源：
  `build-app.mjs` 的 `prepareOfficeResources()` 把 `genoffice.NOTICE`/`xlsx_gateway.NOTICE`/
  `docx_engine.NOTICE`、`docs/office-p5/switches.example.json` 与现场生成的
  `release-manifest.json` 复制进 `Harness.app/Contents/Resources/office/`（随应用签名封存）；
  Electron/Harness 产物不含 Node Office 依赖树；受限 Node 运行时由应用运行时解析（`runtime.rs::resolve_node`），
  缺失时安全降级（`EffectiveSwitches.backend_reason` 标注、界面提示、保留旧 Rust 路径），不因缺失而阻断启动。

## 5 样本与发布前检查集成

- P0 样本池保持不动：`tests/fixtures/office-p0/manifest.json` 共 28 份（pptx 10 / xlsx 9 / docx 9）。
- P5 补充样本（不改 P0 基线；固定 ZIP 时间戳，可复现）：
  `python3 scripts/office-p5/generate-fixtures.py` → `tests/fixtures/office-p5/`
  （`xlsx/青禾试点-P5-混合单位.xlsx`、`docx/青禾试点-P5-混合文本.docx` + `manifest.json`）。
  三格式样本池合并后合计 30 份，每格式 ≥10 份；沿用 P0 可复现生成脚本。
- `scripts/office-p5/release-check.mjs` 校验每格式样本数 ≥10 并在 manifest 注明：
  - 真实 Microsoft Office / WPS 打开与渲染：**未验证**（`preflight.real_office_verified=false`，
    `real_office_status="未验证（无真实 Microsoft Office 环境；不得声称已通过真实 Office 验证）"`）；
  - LibreOffice 校样仅只读（PDF/PNG 对照），永不写回原件（`proof_read_only=true`）。
- 本次未运行任何测试/校验脚本（按用户最新要求）；`scripts/office-p5/release-check.mjs` 的
  `release-manifest.json` 已生成一次（见下“编译检查”说明）。

## 6 前端可见状态

- `Preview.tsx`：Office 流程顶部有新状态条（`office-status` 查询）：写回状态（已启用/内部试用/未启用，
  可显式选择 Node 时说明）、只读（读取停用/编辑停用）、回滚可用性与原因、受限 Node 运行时缺失
  降级提示；`edit=false` 时隐藏“编辑”按钮显示只读说明，保留只读查看（画布/预览/文本视图）。
- `OfficeEditor.tsx`：`switch-disabled` 只读条、Node 会话显示“回滚到旧 Rust 后端”按钮
  （`rollbackDocument`），Node 写回不可选时显示原因而不是按钮；“使用受限 Node 引擎”仅在
  `switches.node_write_selectable !== false` 时显示。
- `Panel.tsx`：`Versions` 面板显示每格式开关/回滚状态与“回滚到旧 Rust 后端”按钮
  （`ws.rollbackFormat(format)`）；`ArtifactCard` 菜单提供“校验快照”“另存历史版本”。
- 常量：`documents.ts` 新增 `switchReadOnlyReason`、`rollbackDocument`、`rollbackFormat`、
  `fetchOfficeStatus`、`changeOfficeSwitch`。（注：`fetchOfficeStatus`/`changeOfficeSwitch` 前端封装已于 2026-12-30 清理删除，后端开关与回退能力保留。）

## 7 本次新增 / 修改文件

- 新增：
  - `crates/workspace/src/documents/rollout.rs`、`crates/workspace/src/documents/p5.rs`
  - `scripts/office-p5/{release-check.mjs,generate-fixtures.py}`
  - `tests/fixtures/office-p5/`（2 个补充样本 + `manifest.json`）
  - `docs/office-p5/README.md`、`docs/office-p5/switches.example.json`、`docs/office-p5/generated/release-manifest.json`
- 修改：
  - `crates/workspace/src/documents/{mod.rs,capabilities.rs,txn.rs}`（开关解析/能力过滤/读写门禁/
    发布快照与回滚/恢复副本/草稿固化/状态与兼容说明）
  - `crates/core/src/tools/office_author/{mod.rs,runtime.rs}`（office 工具开关门禁、`kit_manifest`/`verify_kit`、`harness office manifest`）
  - `crates/server/src/web/{artifacts.rs,workspace.rs}`（发布摘要/报告绑定与校验、另存历史版本、
    `/documents/status|switches|rollback|{doc}/rollback` 路由、读取开关门禁、挂载开关配置与回滚日志）
  - `packages/sdk/src/workspace.ts`（P5 类型与 `publish`/`verifyArtifact`/`saveArtifactAs`/`officeStatus`/
    `setOfficeSwitch`/`rollbackDocument`/`rollbackFormat`）
  - `apps/desktop/main/proxyRules.ts`（代理白名单：status/switches/rollback/artifacts verify/save-as）
  - `apps/web/src/workspace/{Preview.tsx,Panel.tsx,OfficeEditor.tsx,documents.ts,state.ts}`、`apps/web/src/main.tsx`
    （用户可见开关/只读/降级/回滚状态、快照校验与另存、`ws` 句柄）

## 8 检查与未验证项

### 8.1 本次实际执行的编译级检查（非测试）

- `cargo check -p harness-workspace -p harness-core -p harness`：通过（仅既有与 P5 无关/未使用提示，无错误）。
- `pnpm --filter @harness/web exec tsc --noEmit`：通过。
- `node scripts/office-p5/release-check.mjs`（非测试的清单生成/校验脚本）：通过，生成
  `docs/office-p5/generated/release-manifest.json`（3 通道、样本池 30 份、真实 Office 标记为未验证）。

### 8.2 未运行项（按用户要求停止测试）

- 未运行 `cargo test`、`node --test`（含 `tests/office-p0.test.mjs`、`tests/office-p5.test.mjs` 如存在）、
  `verify.mjs`、`capability-check.mjs`、`bench-office.mjs`、`scripts/office-p0/probe-behavior.mjs`、
  桌面/浏览器测试与打包安装测试（`pnpm test:office`、`pnpm test:desktop`、`pnpm test:app` 均未运行）。

### 8.3 明确未验证 / 阻断

- **真实 Microsoft Office / PowerPoint / Excel / Word 打开与渲染**：未验证（无真实 Office 环境；
  P5 不把 LibreOffice 结果当真实 Office 验证；发布快照 `office_verified` 恒为 `false`）。
- **真实发布场景未执行**：未执行完整打包安装（`pnpm build:app` / `install_app.py`）、发布快照
  端到端（发布→校验→另存历史版本→编辑原件）与真实多窗口故障演练（杀进程、写盘中断、外部修改同时保存）；
  相关代码路径与单元测试代码仅经编译检查。
- **开关端到端（HTTP/UI 实际点击）未运行**；`scripts/office-p5/release-check.mjs` 只校验静态清单/摘要。
- **回滚演练未运行**：会话级/格式级回滚、活跃会话拒绝、恢复副本写入仅经编译检查，未在运行中的应用执行。
- **真实大模型**：未调用；P5 不涉及模型输出变更。
- `docs/office-p0/` 全部文件保持未改动；`tests/fixtures/office-p0/` 未改动；P4 的 `docs/office-p4/README.md` 等未改。
