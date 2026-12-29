# Harness 重构记录

## Phase 0 · 基线 0a03403

审计范围覆盖 Rust 启动、工具、会话、权限、模型、HTTP 服务、旧桌面入口和测试入口。以下路径指迁移前的目录。旧桌面客户端已从本分支移除。

| 入口 | 依赖与数据流 | 处理 |
| --- | --- | --- |
| src/main.rs、setup.rs | 根据 settings.json 加载模型、沙箱、扩展和工具，组装 CLI 或 Web 服务 | 保留配置和启动参数，拆开客户端和运行时 |
| src/agent、llm、tools | Anthropic 内容块保存历史，适配 Anthropic 和 OpenAI Responses。Agent 调用 ToolRegistry，经权限、钩子和沙箱执行，Observer 汇报进度 | 复用循环、压缩、并发控制、工具和重试，独立抽出任务工作目录 |
| src/web | Axum 维护任务表，Task 持有 Agent、运行句柄、审批通道、内存日志和广播。SSE 序号从 0 开始，支持 after 和 Last-Event-ID | 保留协议与断线补发，修复端口 0 的公告，增加专用桌面启动方式 |
| src/session | 每轮和工具批次后原子改写 JSONL，按 cwd 列表，file-history 单独存检查点 | 通过存储接口接入 SQLite，保留原消息结构及 source，检查点留在磁盘 |
| 旧桌面入口 | 旧客户端启动 harness --web 并使用 REST、Bearer、X-Harness 和 SSE | Electron 管理 Rust 生命周期，SDK 管理协议，React 实现界面。旧桌面客户端、测试、预览依赖和平台资源已从本分支删除 |
| src/web/index.html、src/chrome | 旧浏览器 UI 和用户 Chrome 扩展分别服务独立 Web 和 CLI | 保留兼容入口，等 React 与内置浏览器覆盖相应工作流再评估删除 |

### 数据迁移

桌面新库使用 ~/.harness/data.db，WAL 和事务写入会话及按顺序排列的消息。模型密钥仍经已有用户配置读取，不进入会话表。分阶段切换，先让旧 CLI 和 Web 继续读写 JSONL。历史迁移应保留原件，避免两个写入端同时修改同一份历史。按工作目录核对会话数量、消息顺序、工具调用和结果配对，再考虑统一默认存储。旧版回滚无需降级数据库。

### 验证基线

- 本机 cargo test --offline --locked 通过 538 项单测和 1 项 OAuth 集成测试，6 项忽略。
- 本机现有 target/release/harness，临时 HOME，--bare --web，空项目，无模型。10 次启动到首个 /api/info 返回的中位数 7.49 ms，首次 578 ms。100 次复用连接的 /api/info P95 为 0.18 ms。首次原因未定位，不能据此判定冷启动达标。
- 回归重点包括 OAuth、CLI 补全、工具审批与取消、历史重放、SSE 断线和模型配置。桌面启动、模型首字、工具调度等需单独测量。

## Phase 1 · Electron 开发版

### 使用

需要 Rust、Node.js 24 和 pnpm 10。在仓库根目录运行以下命令。

```sh
pnpm install --frozen-lockfile
pnpm desktop
```

首次启动未指定工作区时进入「无项目」。所有项目外会话共用 `~/.harness/workspaces/` 根目录。空白聊天复用隐藏的 `.draft` 暂存区，首次发消息或启动浏览器、终端等工具时，桌面端将暂存区改名为 `chat-<UUID>`，并在该目录启动会话服务。用 `HARNESS_WORKSPACE="$PWD" pnpm desktop` 在已有项目启动，每个进程服务一个目录。在侧栏选择项目，点击项目旁的箭头可在独立窗口打开。当前窗口有正在运行的任务、草稿、待发送附件或未保存的编辑时会自动保留。使用已有的用户级 settings.json 或 HARNESS_SETTINGS。通过模型设置添加服务会更新共享配置和默认模型。直接填写的密钥保存在用户设置文件中，也可以填写 `${VAR}` 环境变量引用。

### 代码和协议

- `crates/core` 保留 Agent 循环、模型协议、权限、工具和会话接口。生产依赖中没有 Axum。OAuth 登录回调由 server 注入。
- `crates/workspace` 管理任务工作目录、文件和资源互斥、大输出落盘。直接在本机执行，工作目录本身不提供沙箱隔离。桌面入口默认启用逐条审批，要求每次 Bash 与 SSH 调用确认；用户在「能力」中开启 `desktop.full_access` 后不再强制，按用户 `permissions` 配置执行。
- `crates/server` 构建 harness 可执行程序。原命令行和 --web 继续可用。--desktop 使用精简模式，关闭 Chrome 扩展、用户插件、钩子和项目指令加载。Phase 4 增加用户 Skills 和 MCP 的显式开关，默认关闭。独立运行时，标准输出首行含回环地址及本次启动的凭证，应按密钥保护。
- `apps/desktop` 主进程启动 Rust，使用独立 Electron session 通过自定义协议提供本地资源，仅代理允许的接口。主进程为 Rust 请求附加 Origin、Bearer 和 X-Harness。渲染器无 Node 接口，不能获取后端令牌或配置文件原文。
- `packages/sdk` 复用任务、审批和会话 HTTP API。SSE 中断后从最后序号续传。`apps/web` 每 24 ms 按事件顺序批量更新正文与工具记录，按需加载 Markdown。连续成功的工具调用可以展开查看，向上滚动会暂停跟随。窗口刷新后可以在侧栏重新打开运行中的任务。
- `crates/server/src/storage.rs` 维护 SQLite sessions 和 messages 两张表。每次工具批次或轮次结束后用事务保存快照。停止任务时先修复工具调用配对再保存。重启后从消息重建界面。进程内事件、在途任务、进程表、资源队列和审批等待未跨服务重启持久化（P2 持久化与恢复设计见 [p2-runtime-roadmap.md](p2-runtime-roadmap.md)），旧 JSONL 历史未自动导入。 工作区之外的项目归属保存在 sessions 表的 project_id 列（旧库启动时通过 ALTER TABLE 补充），设置归属不会改变会话按工作区列出的方式；`/api/sessions/projects` 按该列分组。

### 验证

```sh
cargo test --workspace --locked --offline
cargo build --release --locked
pnpm test:desktop
python3 scripts/bench-server.py
```

Rust 共 541 项通过，6 项忽略。Electron 测试使用临时 HOME 和本地模拟 Anthropic 网关，验证模型添加、刷新后审批、真实 Bash 读取文件、分段渲染、重启恢复、停止和再次恢复。未调用线上模型。测试不替代真实模型和打包验收。

本机 Release 版在 10 个空 HOME 中从创建进程到首次 /api/info 响应，中位数 8.38 ms，首次 795.45 ms，100 次复用连接请求 P95 为 0.16 ms。数据只覆盖后端与空库。首次启动超过目标，需继续测量。旧基线使用 --web 且复用临时 HOME，两组测试条件不同。

## Phase 2 · 工作空间

### 使用与保留

1. 点击侧栏「资料空间」打开文件面板，可拖动分隔线、最大化、固定文件标签。宽屏下打开会话时，摘要显示当前任务跟踪的更改。默认保持当前视图，打开「跟随 Agent」后，新发布的成果可自动预览。有未保存草稿时仍保留当前文件。
2. 「打开目录」选择已有项目。当前目录下不创建管理文件，拖入聊天的普通文件在发送时复制到项目根目录，重名自动编号。也可点击待发送的文件名提前上传并预览。文件树支持按需展开、右键引用、拖入聊天、搜索文件名和内容。搜索框中输入相对路径后回车可直接预览。对话里通过 `@"文件路径"` 引用文件，发送时相关内容会进入模型请求。
3. 从输入框上方或侧栏选择「不在项目中工作」，上传文件进入 `inputs/`，另有 `work/` 和 `outputs/`。侧栏按「无项目」汇总历史聊天，打开时切回原目录。关闭或归档保留文件。删除会话成功后，桌面端核对目录身份、已保存会话和运行时任务，最后一个使用者删除后才清理专属子目录。旧版 `default`、`ws-*` 和普通项目不参与自动清理。
4. 预览原件后可编辑、移动、另存或「发布成果」。Agent 可调用 `artifact_publish`，传入工作区相对路径及可选标题，用户审批后在产生它的那一轮对话底部出现成果卡片（重开历史会话时同样按轮次放回原位）。在「成果」打开历史版本，选择「查看原件」可继续修改当前文件。在新会话里选择历史版本的「复制并引用」会把该单文件复制进工作区并添加引用。
5. 「变更」显示当前对话中通过 write、edit 等工具留下检查点的文件和本窗口编辑器保存的文件。顶部可按轮次筛选，查看这一轮自己的差异；选择「全部轮次」时点击查看从首份记录到当前磁盘版本的统一差异。对话里本轮变更卡片的「查看变更」会打开这里并定位到对应轮次。终端、外部应用和 Bash 的修改可出现在最近文件活动中，通常没有修改前快照。
6. 「终端」需手动启动，使用本机 Shell，命令不走 Agent 审批。切换标签不会关闭终端。Agent 的 Bash 仍逐次审批，写入可按提示批准一次、接受会话规则或拒绝；开启完全访问后不再逐次审批。当前为本机执行，工作目录和文件 API 的路径限制不提供进程沙箱。

### 实现与边界

- 每个窗口使用独立的 Electron session 和 Rust 服务，同一规范目录复用窗口。桌面文件接口挂载在 `/api/workspaces/{workspace_id}/`，ID 从规范路径派生。服务端通过目录文件描述符逐级打开，只接受有效相对路径，不跟随符号链接，省略 .git、.harness 和非常规文件。编辑器保存校验原内容摘要，使用同目录临时文件替换，版本冲突保留草稿。
- `files`、`files/stat`、`files/content`、`files/download`、`files/upload`、`files/move`、`files/search` 和 `files/diff` 由 Rust 处理。单文件读取、上传和成果快照上限 32 MiB。文本预览和编辑上限 2 MiB。搜索最多检查 10,000 项和 64 MiB 内容，单文件内容上限 1 MiB，最多返回 100 项。编辑器保留本窗口前 50 个文件的基线。差异展示上限 1 MiB 或 5,000 行。
- notify 通过 `events` 发送文件活动，重连时重新取快照。忽略 node_modules、target 和 .venv 的活动，`changes` 最多返回 100 条近期路径。终端使用 portable-pty、WebSocket 与 xterm.js。主进程只给所属窗口和指定终端地址的握手附加凭证。
- Markdown 使用 Streamdown，只解析工作区内的相对图片。每个发布版本在 `~/.harness/artifacts/` 保留独立文件，元数据及本地配图写入 data.db 的 artifacts 和 artifact_images 表。对 2 MiB 以内的 Markdown 最多检查前 64 个图片引用，配图合计上限 32 MiB。历史预览不读取同名新图。另存和复制只导出主文件。
- CodeMirror 编辑 UTF-8 文本，JSON 可展开。CSV、TSV 使用 Papa Parse 分页，Excel 复用 Rust Office 读取器展示有值的行列和公式文本，表格最多展示 10,000 行、150 列。Word、PowerPoint 预览提取文本，复杂排版可用系统应用打开原件。支持 PDF.js 翻页、图片、音视频。HTML 仅查看源码，尚未提供隔离网页执行、Mermaid 渲染和 Office 原版排版。

### 验证

`cargo test --workspace --locked --offline` 通过 543 项，忽略 6 项。`cargo build --release --locked --offline` 通过。`pnpm test:desktop` 启动实际 Electron 和 Rust 服务，仅模型端使用本地 Anthropic 测试网关。

工作空间验收用例在 `tests/workspace.test.mjs`。拖入 CSV 后，网关从收到的内容提取 32 和 55，依次请求写入 SVG、Markdown 和发布报告。审批后验证合计 87、配图解码和差异，再覆盖原件、删除原图、回看第一版。另测拒绝写入、编辑冲突、搜索与移动、终端写入、双窗口上传位置和 JSON、Excel、PDF 预览。原生目录选择与另存对话框、外部应用打开、真实模型和应用打包未自动验收。

## Phase 3 · 内置浏览器

在侧栏「更多」或工作区面板中打开「浏览器」。地址栏用于 HTTP(S) 导航，支持后退、前进、刷新、新建、切换和关闭标签。切到文件、预览或其他面板时，网页视图隐藏，标签继续保留。每个窗口最多 20 个标签。

| 新标签设置 | 登录状态 | 可用范围 |
| --- | --- | --- |
| 临时 | 每个标签独立，关闭时请求清除 | 手动标签默认选择，Agent 标签固定使用 |
| 此项目保留 | 按工作区 ID 使用持久化分区 | 同一项目手动打开的标签 |
| 跨项目保留 | 同一 Electron 用户数据目录共享持久化分区 | 明确选中该项的手动标签 |

Agent 仅可操作本轮创建的标签。默认逐次审批，点击「查看浏览器」可检查当前页面。当前对话的 `open` 和 `focus` 默认展开浏览器并选中目标标签。后台查资料时，Agent 可传 `visible: false`，这时仅在勾选「跟随 Agent」后自动切换。自动切换会避开未保存的文件编辑。连续成功的操作在对话内合并，展开后可查看参数和结果。

「接管」暂停本轮后续浏览器调用。遇到登录、验证或需要人工确认的步骤，Agent 也可用 handoff 请求用户接管。完成操作后再点「交还控制」。浏览器调用最长等待 30 分钟。接管不会撤销已经发出的网页请求，也不会暂停其他工具。交还前请检查页面上是否有不希望发送给模型的信息。

本轮成功结束后，最后一次前台打开或选中的标签转为用户的临时标签，保留原页面和导航历史，后续轮次无法访问。其余本轮标签自动关闭。失败或取消会关闭本轮所有 Agent 标签。手动打开的标签不受影响。

网页触发的直接下载会进入「下载管理」，选择保存后重新发起 GET 请求。Agent 也可以提交 download 操作，审批通过后直接保存。单文件上限 32 MiB，使用工作区上传接口处理重名，临时空间存入 inputs，项目存入根目录。下载记录保留在窗口内，最多 50 条，移除记录不会删除已保存文件。暂不支持需要 POST、一次性链接或 Blob 的下载。

### 代码与边界

- `apps/desktop/main/browser.ts` 管理每个窗口的 WebContentsView、分区、下载和控制权。网页禁用 Node 集成，开启上下文隔离和 Chromium 沙箱，默认拒绝权限请求和弹窗。网页分区不注册桌面应用协议。桌面主进程仅在所属工作区的独立 WebSocket 握手中向浏览器 RPC 服务传递凭证。
- `crates/server/src/web/browser.rs` 仅在桌面模式注册 browser 工具。请求按轮次串行，经 `/api/workspaces/{workspace_id}/browser` 发送。请求包含独立序号，轮次结束或中断释放标签。现有 CLI 的 Chrome 扩展保持独立。
- `apps/desktop/main/page.ts` 在隔离环境中读取主文档的可见文本和控件，快照最多 24,000 个文本字符和 100 个控件。优先使用快照返回的 ref。页面变化后重新读取。固定 CDP 方法负责点击、输入和 JPEG 截图，截图作为图片块传给支持图片的模型。浏览器工具不提供任意脚本执行或通用 CDP 接口。未覆盖跨域框架内部操作、复杂登录弹窗及完整的辅助功能树。
- `apps/web/src/workspace/Browser.tsx` 和 `packages/sdk/src/workspace.ts` 管理地址栏、视图位置、用户操作和下载记录。网页视图位置由桌面 UI 提供，模型不能设置视图尺寸或切换登录分区。

### 验证

`tests/browser.test.mjs` 用本地模拟模型驱动真实 Rust 与 Electron。搜索用例验证自动展开侧栏、选中网页、保留结果和下一轮标签隔离。后台比价用例访问两个不同端口的本地测试站点，按快照引用填写 M1，选择 CNY，点击查询，从返回的页面提取 310 和 275。验证截图到达模型请求、人工交还、文件下载，并经审批运行 Python 标准库脚本，生成并发布 `outputs/compare.xlsx`，在预览表格中核对两个来源和数值。另测手动导航、下载确认、双窗口存储分区、人工接管和取消清理。未使用线上模型、真实账号或第三方付费服务。

## Phase 4 · 通用 Agent 能力

### 正常任务入口

侧栏「插件」与 `/plugins`、`/skills`、`/mcp` 共用一个插件页。用户配置中的 `desktop` 控制扩展加载，`desktopDisabledSkills` 和 `desktopDisabledMcpServers` 记录逐项停用状态。三个扩展来源默认关闭。界面通过 `POST /api/extensions/switch` 单独更新开关，通过 `POST /api/extensions/skills` 添加独立的 SKILL.md。MCP 编辑器管理用户的 `mcpServers`。保存更改后，界面与 `/reload-plugins` 共用 `POST /api/extensions/reload`，替换当前工作区的工具和状态，复用配置未变的健康连接。运行中的任务在本轮完成后更新工具。完整访问、子代理和默认工具模式仍以启动配置为准。

桌面端仅加载用户技能、命令、用户级自定义代理和已启用插件的声明式组件。插件技能和命令受技能开关控制。项目指令、项目技能、项目插件、项目代理和插件 hooks/MCP/LSP/bin 均关闭。用户和插件代理会移除自动记忆、后台启动、初始提示和工作树隔离。技能中的内嵌命令沿用 Bash 审批，frontmatter 不授予权限或加载 hooks。

桌面每个 MCP 服务的启动总预算为八秒，包含配置辅助程序、初始化和全部 tools/list 分页。超时保留失败状态并清理 stdio 子进程，避免阻塞 Electron 的二十秒握手窗口。CLI 与旧 Web 的连接超时语义保持不变。

| 工具模式 | 可用范围 |
| --- | --- |
| Minimal | Bash 与后台命令生命周期控制 |
| Standard | 文件、Code Mode、网页访问、浏览器、成果、提问、已启用 Skills 和只读记忆检索 |
| Full | Standard 加已启用 MCP、内置子代理、配置的 SSH 和已有专用工具 |

工具模式按会话固定。过滤后重建 Code Mode 和子代理注册表，每个任务持有独立 Forks，避免 Skills 通过其他会话的代理工具集执行。JSONL 头与 SQLite 会话保存 tool_mode，重载模型、恢复和分叉保持原范围，未知模式拒绝恢复。CLI 暂只恢复旧版无模式及 Full 会话，受限模式需在桌面继续。权限模式独立，不因工具模式改变。

运行中可追加普通文本与文件引用，下一步进入模型请求。停止会保存尚未消费的用户输入。界面显示模型请求阶段、重试、上下文占用和压缩结果，可以输入压缩保留重点。子代理复用 explore、general-purpose 和 fork，可查看状态、工具活动并停止。

追加输入与取消共用任务状态锁，Inbox 唤醒回调延后执行，避免发布输入与取消保存之间的竞争。已取消或失败的任务只接受显式继续，迟到的后台报告不会自动重启任务。请求失败时也保存尚未消费的用户输入。

### 记忆与定时任务

- 工作区记忆位于 ~/.harness/memory/workspaces/{workspace_id}/MEMORY.md，由用户维护，不自动学习。最多 32 KiB，跨进程文件锁和摘要版本校验处理并发编辑，冲突保留草稿。路径通过已打开目录句柄读取，拒绝符号链接。新建与恢复任务预载最多 8 KiB、200 行，已打开任务保持稳定前缀，模型通过 memory_search 检索其余内容。
- SQLite scheduled_tasks 表按工作区持久化一次或重复任务，每个空间最多 100 项，重复间隔至少 60 秒。只在该工作区后端运行时调度，无系统唤醒或自动启动。过期重复时段合并为一次补跑，原子领取和 30 秒续期租约避免活跃执行重叠。
- 定时执行走 create_task 和正常审批。记录创建失败及上次会话 ID，执行中的错误在会话内展示。暂停或删除只影响未来触发，已启动会话可正常停止。先领取时段再创建会话，领取后崩溃可能跳过该次，不保证恰好一次执行。

### 沙箱与 SSH

继续复用用户配置的 Seatbelt 和 bubblewrap。/api/info 返回脱敏运行状态，界面明确显示未隔离的本机执行。Agent Bash 与 SSH 默认均需逐次批准，用户开启完全访问（`desktop.full_access`）后按用户 `permissions` 配置执行。用户交互终端和 MCP 进程不在 Agent 命令沙箱内。

用户配置 ssh.targets 后，Full 模式可调用 ssh 工具。模型只能选择配置的目标并提交命令和超时，不能提供 SSH 选项或主机。固定 OpenSSH 参数启用 BatchMode、严格主机密钥检查，禁用转发、TTY、复用和本地命令。客户端不继承模型密钥。本机沙箱限制客户端，不能隔离远端。远端需有 Bash，预先建立 known_hosts 与无交互认证。

当前 SSH 提供远程命令执行，本地文件工具、终端、预览和检查点继续操作本机。尚未实现远程工作区同步、远程成果预览、断线续跑或远端沙箱。超时或取消关闭 SSH 客户端，不保证终止远端脱离连接的进程。

### 验证

新增 Electron 能力验收覆盖用户 Skills 真正加载与展开、能力开关重启生效、记忆冲突保留草稿、上下文和手动压缩、定时任务触发、暂停、持久化、历史恢复和删除。原桌面验收增加运行中追加、取消后保存和重启恢复。SSH 使用本地进程与命令构建测试，没有连接真实服务器。

本轮 `cargo test --workspace --locked --offline` 在允许本机回环监听与临时工作树的环境中通过 578 项，忽略 6 项。新增 HTTP 集成测试覆盖真实 stdio MCP 的启用、审批与调用，用户及项目扩展加载边界，子代理执行，Code Mode 过滤，以及工具模式在配置重载、分叉和重启恢复后保持。MCP 超时测试检查初始化和工具发现挂起后的失败状态与子进程回收，任务测试检查追加指令与取消竞争及错误保存。

`cargo build --release --locked --offline`、`cargo clippy --workspace --all-targets --locked --offline`、React 与 Electron 构建均通过。`pnpm test:desktop` 六项全部通过，使用真实 Electron 与 Rust 后端及本机模拟模型。构建仍有前端大 chunk、依赖中的 use client 指令和 Clippy 风格告警。受限沙箱不允许部分测试需要的回环监听、FSEvent 和工作树目录写入，需要授权测试环境。

当前分支使用 Electron、React 和 Rust，不再包含 Go 桌面客户端。

移除旧客户端后重新运行 `cargo check --workspace --locked --offline`、React 与 Electron 构建，以及六项 Electron 端到端测试，全部通过。中英文 README 和本地开发说明已清理旧客户端的构建与兼容测试入口。删除仅限仓库内的旧客户端目录，用户配置、会话数据和系统已安装应用保持原样。

### 后续验收

新客户端支持 Anthropic Messages、OpenAI Responses 与 OpenAI Chat Completions（`openai-chat`）协议。仍需完成线上模型、真实远程 MCP 与 SSH 验收、完整远程工作区、旧会话导入和应用打包。

## Phase N · 会话项目归属与编排

- **项目归属**：会话在 `sessions` 表的 `project_id` 列记录归属（旧库启动时 `ALTER TABLE` 补列）。`POST /api/tasks` 创建任务时接受 `project_id`，`POST /api/sessions/{id}/project` 可修改或传 `null` 清除；归属不改变会话按工作区列出的方式，`GET /api/sessions/projects` 按该列分组。
- **会话编排工具**：Full 工具模式且启用子代理的主代理（非子代理类型）获得六个工具，`session_create` / `session_list` / `session_send` / `session_wait` / `session_read` / `session_stop`，操作同一工作区任务表中的其他会话：创建（默认继承调用方的 `project_id`，立即返回 `session_id`，结束时向调用方收件箱推入 `<session-notification>` 报告并在其空闲时开始一轮）、列出、发消息、等待（`session_wait` 始终非阻塞，只返回状态快照；仅当创建者取回自己已完成子会话的快照时确认该子会话的完成报告，第三方查询不消费创建者的通知；同一会话的重复完成报告替换未消费条目）、读取、停止。实现复用 `POST /api/tasks` 与普通消息路径，使被编排的会话与用户直接启动的任务行为一致。
- **项目概览接口**：`GET /api/sessions/overview` 按 `project_id` 分组返回会话列表（每项含 `status`、`waiting_on_user`、`last_text`，没有活动任务的已保存会话按空闲列入），并给出每组 `running` 与 `waiting_on_user` 计数，供桌面侧栏展示。
- **工作区与项目区分**：侧栏文件夹列表改称「工作区」，`project_id` 归组与概览称「项目」，两者不是同一概念。
- **协调者独立入口**：侧栏新增「新建项目」入口，创建 `orchestrator: true` 的任务：自动生成或继承 `project_id`，只保留 `session_*` 与只读上下文工具（无 `bash`/`edit`/`write`），系统提示改为项目协调者——必须用 `session_create` 派发每项工作，不得亲自执行；派发的会话继承其项目。`orchestrator` 随会话 `Meta` 与 SQLite 列持久化，`session_json`、`Task summary` 和概览输出均带该标记，概览显示「协调者」徽标。
- **子代理 vs 会话提示**：有 `session_*` 时系统提示明确区分：`agent` 在本对话内运行、结果临时回传；`session_*` 是项目里独立可见的对话，用于独立工作项或项目线程。
- **设计来源**：工具化派生自 Codex 把子任务交给独立会话并在工具层管理的做法，项目分组的协调者/线程模型参考 Claude Projects；两者在此合并为同一任务表上的 `project_id` 归属与 `session_*` 协调工具。

## Phase R · 运行时与调度重构

- **三个生命周期分离**：对话推进（Agent Loop、模型请求、历史）与任务执行（每会话 Runtime、工具调度、进程表）、资源所有权（工作区共享调度器）解耦。一个未结束的工具、进程或资源锁不再把其他事情绑在一起。
- **消息控制**：Queue 排队（自然边界）、Steer 追加（尽快到安全边界；前台命令转入后台、脚本停在命令处、未完成的模型请求在 1 秒宽限期后带上消息重新请求）、Stop 停止（取消当前轮次、终止前台进程组、修复历史、保留未读排队消息）。未读消息可撤回；后台命令与后台子 Agent 不因轮次停止被杀死。
- **统一工具调度**：登记任务 → PreToolUse → 权限检查 → 资源准入 → 执行 → PostToolUse → 按原始顺序返回；独立工具并行推进，等待权限/资源/慢 Hook 不阻塞同批其他工具；同文件连续编辑通过 `FileOrder`/`FileClaim` 保留声明顺序（顶层调用、Code Mode 嵌套按脚本提交顺序、`office_author` 输出）；PostToolUse/PostToolUseFailure/PermissionDenied/PostToolBatch 可被 Steer 跳过并保留已执行结果（Hook 边界与执行前准入不设 350ms 宽限期，Steer 到达即响应，撤回不恢复已跳过 Hook）；执行前等待可撤销。
- **中断策略**：工具声明 Cancel（只读）、Cooperate（Bash/SSH/Code/Agent/Wait）、Finish（Edit/Write/有副作用 MCP），由调度器统一执行，不再在工具内加特殊中断判断。
- **独立进程生命周期**：Bash 与 SSH 共用 `runtime/process.rs` 的进程生命周期；`yield_time_ms` 或 Steer 将前台进程交接为后台，保留原进程、进程组、输出、超时截止时间、沙箱和资源守卫，不重跑也不重算超时；每会话 8 个后台槽位，满时在 `capacity` 阶段等待并重新申请。
- **资源调度**：`Concurrent` / `WorkspaceRead` / `Workspace` / `File` / `Resource` / `Startup`；多资源原子申请、冲突请求公平排队、取消即撤销；被后台持有者挡住约 1 秒后明确返回资源、占用者与后台 `shell_id`，不再沉默等待一分钟；worktree 是独立工作区（仍共享 `.git`）。
- **Runtime 观测与接口**：任务摘要带 `runtime.calls`（阶段、耗时、原因、资源占用/排队或等待任务）、`runtime.processes`、`runtime.tasks`（MCP 长任务）与 `runtime.agents`（活动子代理及其 `wait`），以及按 `wait_priority` 返回优先级最高（同优先级取最早调用）的 `wait`；所有条目带 `Identity`（`session`/`task`/`agent`/`agent_type`，子代理 `task` 为父任务数字 ID）；任务摘要与 SSE 提供 `queued`、`queue`、`waiting`、`waiting_tasks`、`request_progress`，并新增实时 `runtime` 与 `status` 事件；`/api/runtime/resources` 返回 `{entries, tasks}`；后台命令/MCP 任务自然退出与用户停止触发 Runtime 变更并唤醒模型；`POST /api/tasks/{id}/processes/{shell_id}/stop` 兼容 `shell_N` 与 `mcp_N`（MCP 请求取消后继续持锁并查询远端终态）；SDK 暴露 `Delivery`、`RuntimeSnapshot`、`withdraw`、`stopProcess`、`resources()`；桌面端运行任务菜单（含 MCP 任务）与等待原因由快照驱动，多工作区切换通过 `serverActive` 探测、5 秒宽限期与 `retain` 避免误杀后台任务。
- **验收基线**。2026-12-28 Rust 136 项和桌面 116 项通过，包含 Chrome 扩展与 macOS 原生通知。隔离的真实模型单独验证通过。详见架构文档第 7.3 节。
- **文档与后续**：当前架构与限制见 [architecture-runtime.md](architecture-runtime.md)；P2 长期设计（统一任务管理器、稳定 Runtime 协议、自动工作树、可恢复任务状态、运行时指标、清理工具内部调度）见 [p2-runtime-roadmap.md](p2-runtime-roadmap.md)。
