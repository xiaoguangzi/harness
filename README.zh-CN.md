# harness

[English](README.md) | 简体中文

一个用 Rust 编写的极简编码代理（coding-agent）框架。它通过原生 HTTP（带流式传输）与任意组合的 LLM 网关通信，支持 Anthropic Messages、OpenAI Responses 或 OpenAI Chat Completions 协议。

## 环境要求

- Rust 1.88+
- `PATH` 上需要有 [ugrep](https://github.com/Genivia/ugrep)，供 `grep` 和 `glob` 工具使用（`apt install ugrep` / `brew install ugrep`）
- Linux 上[粘贴图片](#粘贴图片)需要 `wl-paste`（[wl-clipboard](https://github.com/bugaevc/wl-clipboard)，Wayland）或 `xclip`（X11）；macOS 无需额外安装

## 用法

安装一次，之后即可在任意项目目录运行 `harness`：

```sh
cargo install --path crates/server                  # 装到 ~/.cargo/bin；或加 --root ~/.local 装到 ~/.local/bin
```

```sh
export ANTHROPIC_API_KEY=sk-ant-...     # 或 OPENAI_API_KEY，或按下文配置网关
harness                                 # 交互式 REPL（/exit 退出）
harness "list the files"                # 一次性模式
harness -- -v is broken: fix it         # `--` 之后的全部内容都是提示（未知选项会报错）
harness --continue                      # 继续当前目录最近的会话（见下文）
harness --worktree=feature "..."        # 在仓库的 git worktree 中工作，分支 harness/feature（见下文）
harness --sandbox                       # 在操作系统沙箱中运行模型的命令（见下文）
harness --chrome                        # 让模型通过扩展使用你自己的 Chrome（见下文）
harness --permission-mode default       # 运行会改动东西的工具调用前先询问（见下文）
harness --plugin-dir ./my-plugin        # 本次运行额外加载某个目录中的插件（见下文）
harness provider add relay              # 添加 LLM 网关，会询问 URL、密钥和模型（见下文）
harness plugin install fmt@team         # 安装插件（见下文；harness plugin help）
harness chrome install                  # 安装 chrome_* 工具所用的浏览器扩展（见下文）
harness --check-plugins                 # 报告每个已启用插件加载了什么、没加载什么
harness --output-format json "..."      # 一次性模式，输出供脚本使用的 JSON 结果（见下文）
harness --bare "..."                    # 不加载插件、hooks、MCP 服务器、技能和 AGENTS.md 启动
harness --advisor opus                  # 让模型在关键节点咨询更强的模型（见下文）
harness --help                          # 查看全部选项
```

拉取更新后重新执行 `cargo install --path crates/server`。开发时用 `cargo run --release -- <参数>` 效果相同。

| 环境变量 | 默认值 |
|---|---|
| `HARNESS_SETTINGS` | 读取这个[配置](#配置)文件，代替 `~/.harness/settings.json`（`--settings FILE` 优先） |
| `HARNESS_MODEL` | 配置中的 `model`，否则使用环境变量提供的 `anthropic/claude-opus-5` 或已启用服务中列出的第一个模型 |
| `HARNESS_SUBAGENT_MODEL` | 配置中的 `subagent_model`，否则与主模型相同 |
| `HARNESS_MAX_TOKENS` | 配置中的 `max_tokens`，否则默认 `64000`，DeepSeek 的 low 为 `8192`、medium 为 `16384`，窗口至少 256,000 Token 时 medium 为 `32768`。provider 和单个模型设置优先 |
| `HARNESS_EFFORT` | 配置中的 `effort`，否则 DeepSeek 默认 `medium`，其他模型默认 `high` |
| `HARNESS_ADVISOR_MODEL` | 配置中的 `advisor_model`，否则不使用顾问；`off` 表示关闭（`--advisor` 优先） |
| `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`、`ANTHROPIC_BASE_URL` | 隐式的 `anthropic` provider |
| `OPENAI_API_KEY`、`OPENAI_BASE_URL` | 隐式的 `openai` provider（Responses API） |
| `HARNESS_SANDBOX` | `1` 或 `0`：开启或关闭[沙箱](#沙箱)（`--sandbox` / `--no-sandbox` 参数优先） |

## 脚本调用

`--output-format json` 让一次性运行在结束时向 stdout 输出一个 JSON 对象，此外什么都不输出：`result`（模型最后的回答）、`is_error` 和 `error`、`session_id`（可用于 `--resume`）、`model`、`requests`、`duration_ms` 和 `usage`（输入、缓存读写、输出 token）。`--output-format stream-json` 在运行过程中每行输出一个 JSON 对象：`init`（会话、模型、工作目录、工具名）、`text`（回答中每个完成的文本块）、`tool_call` 和 `tool_result`（按 `id` 配对）、每次请求的 `usage`、`retry`、`compact`、`hook`，最后是同样的 `result`。退出码为 0，出错为 1，被中断为 130。和文本模式一样，运行会等它启动的后台工作完成。

`--bare` 以精简、可预期的方式启动：不加载配置里的插件、hooks 和 MCP 服务器，不从目录读取技能、命令和自定义代理，也不读 `AGENTS.md`；provider、沙箱、内置工具和内置代理照常可用，`--plugin-dir` 仍会加载它指定的插件。

```sh
harness --bare --output-format json "列出 src 里的 TODO 注释" | jq -r .result
```

## 配置

所有配置都在一个文件里：`~/.harness/settings.json`（或 `--settings FILE` / `$HARNESS_SETTINGS`）：

```json
{
  "model": "relay-a/claude-opus-5",
  "effort": "high",
  "providers": { "relay-a": { "protocol": "anthropic", "base_url": "https://relay-a.example.com", "api_key": "${RELAY_A_KEY}" } },
  "mcpServers": { "exa": { "url": "https://mcp.exa.ai/mcp" } },
  "sandbox": { "enabled": true }
}
```

| 键 | 说明 |
|---|---|
| `model`、`subagent_model`、`effort`、`max_tokens`、`context_window`、`providers` | 模型和 [LLM 网关](#llm-网关) |
| `advisor_model` | 主模型咨询的[顾问](#顾问advisor) |
| `memory` | 设为 `false` 时，新会话不使用[记忆](#记忆)和历史对话 |
| `git_status` | 设为 `false` 时，会话开头不带 [git 快照](#项目说明) |
| `worktree` | 如何创建 worktree：`root`、`base_ref`、`copy`、`symlink_directories`、`setup`（见[子代理](#子代理subagents)） |
| `code_mode` | 设为 `false` 时没有 `code` 工具：[Code mode](#code-mode) |
| `chrome` | 设为 `true` 时模型获得 `chrome_*` 工具：[Chrome](#chrome) |
| `deepseek` | `deepseek_search` 和 `deepseek_fetch` 用的 `api_key`：[网页](#网页) |
| `mcpServers` | [MCP 服务器](#mcp-服务器) |
| `sandbox` | [沙箱](#沙箱) |
| `desktop` | 桌面能力开关与默认工具模式，见下文 |
| `ssh` | 用户预配置的远程 Shell 目标，见下文 |
| `permissions` | 哪些工具调用先询问或被拒绝：[权限](#权限) |
| `shell` | [模型所执行命令的环境](#命令的环境) |
| `hooks` | [Hooks](#hooks) |
| `statusLine` | REPL 的[状态栏](#状态栏) |
| `enabledPlugins`、`extraKnownMarketplaces`、`pluginConfigs` | [插件](#插件plugins) |

所有键都可省略，未知的键会报错。不读取任何能执行代码或放宽沙箱的项目配置（包括项目的 `.mcp.json`）：否则仓库可以把带着你 API key 的请求发到它自己的服务器、启动 MCP 命令或 hook，或放宽沙箱。项目中的 `.harness/agents`、`.harness/skills`、`.claude/` 下的同名目录及 `.agents/skills` 仍会读取，因为它们只增加提示词（技能中的 `` !`command` `` 行与模型自己的 `bash` 命令一样运行，开启沙箱时在沙箱内）；项目的 `.worktreeinclude` 只用来选择要复制进新 worktree 的 gitignore 文件。插件的 hook 和 MCP 服务器会在沙箱外运行命令，因此只能在这里启用。旧版本读取 `~/.harness/providers.json`、`mcp.json` 和 `sandbox.json`；这些文件存在时 harness 会给出警告，其内容应移到上面对应的键下（`default_model` 改名为 `model`）。

`worktree` 部分控制[子代理](#子代理subagents)和任务可以使用的 git worktree：

```json
{
  "worktree": {
    "root": "~/.harness/worktrees",
    "base_ref": "head",
    "copy": [".env", ".env.local"],
    "symlink_directories": ["node_modules"],
    "setup": ["npm ci"]
  }
}
```

`root` 默认为 `~/.harness/worktrees`；相对路径相对于 harness 启动时所在的目录。`base_ref` 为 `head`（默认）或 `default`（`origin/HEAD`，取不到时用 `HEAD`）。`copy`（以及仓库的 `.worktreeinclude`）从主检出复制 gitignore 的文件，`symlink_directories` 从主检出链接目录，`setup` 命令以 `sh -c` 在新 worktree 的根目录运行，和 hook 一样不在沙箱内。setup 失败会让 worktree 创建失败。

## 桌面本地 API

独立浏览器 UI 与 `--web` 模式已移除，请使用桌面端。桌面端启动 `harness --desktop`，它在临时回环端口提供下述 JSON/SSE API，并在 stdout 打印一行握手（`url`、`token`、`workspace_id`）。Electron 渲染进程只通过自己的 `app://harness` 源访问它；请求需要启动时的 token、必须携带该 `Origin`，改变状态的请求还需要 `X-Harness` 请求头。任务沿用与 CLI 一致的系统提示词、工具和权限规则。

即使没有可用的 provider，服务器也会启动，因此可以在应用里配置第一个模型。该 API 能执行命令，所以做了防护：每个 API 请求都需要握手行里的 token，请求必须来自 `app://harness` 源，改变状态的请求还需要 `X-Harness` 请求头。应用保存的配置文件只有其所有者可读。

| 端点 | 说明 |
|---|---|
| `GET /api/info` | 生效的 provider、已配置的 provider（包括已关闭的）、配置文件、agents、skills、MCP 状态 |
| `POST /api/providers/enabled` `{provider, enabled}` | 启用或关闭一个已配置的 provider，保留其设置和模型；关闭最后一个时服务器仍保持可用 |
| `POST /api/config` `{text}` | 校验、保存并应用配置文件 |
| `GET /api/tools`、`POST /api/tools/{name}` `{input}` | 列出 / 调用工具 |
| `GET/POST /api/tasks` `{prompt, agent?, model?, effort?, subagent_model?, title?, worktree?}` | 列出 / 创建任务（`worktree: true` 为任务创建一个 worktree）；任务摘要带 `queued` 未读消息（含 `delivery`）、`wait` 和实时 `runtime` 快照（`calls` 含阶段、耗时、原因、资源占用者/持有者/排队状态或等待任务，`processes`，运行中的 MCP 长任务 `tasks`，以及带各自运行时和等待原因的子代理 `agents`） |
| `POST /api/tasks/{id}/fork`、`POST /api/sessions/{id}/fork` | 把一个空闲任务或一个已保存会话复制成新的空闲任务（同时保存为新会话），返回新任务摘要；可选的 `{"turn": n}`（从 0 开始的用户消息序号）只保留到该消息的回复为止 |
| `POST /api/tasks/{id}/messages` `{prompt, images?, delivery?}`、`/messages/{message}/withdraw`、`/processes/{shell_id}/stop`、`/model` `{model}`、`/effort` `{effort}`、`/subagent-model` `{model}`、`/cancel`；`DELETE /api/tasks/{id}` | 驱动任务；`delivery` 为 `steer`（默认，尽快到边界）或 `queue`（等自然边界）；`withdraw` 撤回模型尚未读取的消息；`/processes/{shell_id}/stop` 停止一个后台命令（`shell_N`）或 MCP 长任务（`mcp_N`），用户停止会唤醒空闲任务让模型处理；`/cancel` 停止当前轮次（后台命令保留，需显式停止）；`/effort` 与 `/subagent-model` 像 CLI 的 `/model` 一样设置本会话的思考强度和子代理模型（`null` 恢复配置默认）；删除任务时也会删除其已保存的对话 |
| `GET /api/runtime/resources` | 跨会话调度视图 `{entries, tasks}`：已持有或排队中的资源声明（`resources`、`owner`、`session`、`task`、`agent`、`agent_type`、`background`、`running`），以及所有活动会话和子代理运行时中运行中的 MCP 长任务 |
| `GET /api/tasks/{id}/runtime`、`/runtime/events?after={seq}`、`/runtime/metrics` | [运行协议 v1](docs/architecture-runtime.md#runtime-v1) 的任务快照、可重放事件流和会话指标 |
| `POST /api/tasks/{id}/runtime/{task_id}/cancel`、`/runtime/wait` | 取消单个调用，或按 `{task_ids, mode?, timeout_ms?}` 等待结果。超时保留原任务 |
| `POST /api/tasks/{id}/runtime/recover`、`GET /api/tasks/{id}/runtime/{task_id}/output` | 用 `{task_id, action}` 接管本地命令（`adopt`）或确认已核对中断记录（`acknowledge`），按需读取命令输出 |
| `GET /api/tasks/{id}/subagents`、`GET /api/tasks/{id}/subagents/{agent_id}`、`POST /api/tasks/{id}/subagents/{agent_id}/stop` | 列出 / 查看某个子代理及其对话记录 / 停止该任务的子代理；列表包含随会话保存的子代理，活动子代理带 `runtime` 快照 |
| `POST /api/tasks/{id}/permissions/{question}` `{answer, message?}`、`/mode` `{mode}` | 回答 `permission` 事件（`allow`、`always`、`deny`），或设置该任务的[权限模式](#权限) |
| `POST /api/tasks/{id}/questions/{question}` `{status, index?, text?}` | 回答 `user_question` 事件：`selected` 加从 0 开始的 index，`custom` 加 text，或 `cancelled`；结束后发出 `user_question_answered`，带 `status`（`selected`、`custom`、`cancelled`，调用已不在时为 `dropped`）和 `answer` |
| `GET /api/tasks/{id}/events` | server-sent events：先回放该任务的日志，再实时推送（可通过 `Last-Event-ID` 恢复）；`reset` 事件表示之前的内容不再显示（回退之后）；`context` 事件带 `used_tokens`、`context_window_size` 和 `used_percentage`；`queue` 事件带未读消息数，`waiting` 表示任务等待用户输入，`waiting_tasks` 列出 `wait_tasks` 正在等待的任务，`request_progress` 报告模型请求阶段；`runtime` 事件实时推送 `{runtime, wait}` 快照（仅实时、不写入回放），`status` 事件带 `{status, model, active, started, elapsed, wait, runtime}`，在等待原因或活动状态变化时立即推送 |
| `GET /api/tasks/{id}/checkpoints`、`POST /api/tasks/{id}/rewind` `{message, code, conversation}` | 任务可以回到的提示，以及执行回退 |
| `GET /api/sessions`、`POST /api/sessions/{id}/resume`、`DELETE /api/sessions/{id}` | 这个目录下保存的会话——与 CLI 的 `/resume` 列出的是同一批——在任务中继续其中一个，以及删除其中一个 |
| `GET /api/sessions/projects`、`POST /api/sessions/{id}/project` `{project_id}` | 按 `project_id` 分组的会话（未归属的归入 `null`），以及把会话归到某个项目或用 `project_id: null` 清除归属；返回带 `project_id` 的更新后会话 |
| `GET /api/sessions/overview` | 项目概览：按 `project_id` 分组列出会话，每个会话带 `status`、`waiting_on_user` 和 `last_text`（没有活动任务的已保存会话列为空闲），每组还有 `running` / `waiting_on_user` 计数 |
| `GET /api/plugins`、`GET /api/plugins/details?id=…`、`GET /api/plugins/marketplaces`、`GET /api/plugins/available` | 已安装插件的详情（各自会加入什么或为何失败、它们的设置及是否已回答——敏感答案的值不会传出）、从市场取回的单个插件详情、已知市场、以及各市场提供的插件 |
| `POST /api/plugins/install` `{id, options?, secrets?}`、`/uninstall` `{id, keep_data?}`、`/enable` 与 `/disable` `{id, enabled}`、`/configure` `{id, options?, secrets?}`、`/update`；`POST /api/plugins/marketplaces/add` `{source, auto_update?}`、`/remove` `{name}` | `harness plugin …` 做的事，供桌面端和浏览器控制台使用：`options` 与 `secrets` 代替 CLI 的提问回答插件的 `userConfig`，敏感答案写入 `~/.harness/plugins/secrets.json`；改动在下次启动或服务器重启后生效 |

## 桌面端

### 构建独立的 macOS 应用

安装 Xcode 命令行工具、Rust、Node.js 24 和 pnpm 10，在仓库根目录运行以下命令。首次构建需要下载依赖和 Electron。

```sh
pnpm install --frozen-lockfile
pnpm install:app
open /Applications/Harness.app
```

日常更新时用 `⌘Q` 退出 Harness，运行 `pnpm install:app` 即可重新编译并安装到 `/Applications/Harness.app`。脚本校验签名后再替换应用，若安装后校验失败会恢复原版。每次成功升级后，`target/backups/<时间戳>/Harness.app` 只保留升级前的一个版本。重复安装相同构建会保留原备份。`cargo clean` 会清除此目录。

只需构建时运行 `pnpm build:app`，产物为 `target/Harness.app`。应用包含本机架构的 Rust release 后端、Electron 主进程、Web 界面和运行依赖。版本号取自 Cargo 工作区，使用本地临时签名，未做 Apple 公证。

`pnpm test:app` 会重新构建，将应用复制到仓库外，用临时用户目录验证界面和 Rust 服务的连接，并在临时目录测试安装、备份轮换和回退。测试不调用模型，也不会改动已安装的应用。

### Electron 开发版

在仓库根目录使用 Node.js 24、pnpm 10 和 Rust 运行。首次启动需要下载 Electron。

```sh
pnpm install --frozen-lockfile
pnpm desktop
```

`pnpm desktop` 启动后会交还终端，可以关闭启动它的 Bash 窗口。默认关闭桌面窗口后，工作区、草稿和正在执行的任务仍会保留。在 macOS 上点击程序坞图标恢复窗口，右键选择工作区，按 `⌘Q` 退出并停止任务。其他平台关窗时最小化到任务栏。再次运行 `pnpm desktop` 会复用已有实例。调试时可以在构建后用 `pnpm --filter @harness/desktop start:foreground` 查看终端日志。

在 **设置 → 后台运行** 中可关闭关窗常驻，并选择熄屏时的行为。默认仅在至少一个项目有运行中或等待中的任务时阻止电脑自动睡眠。等待定时任务时可以选择「只要 Harness 在运行」，空闲时也会耗电。选择「跟随系统」可关闭防睡眠。屏幕仍可正常熄灭和锁定。合盖、手动睡眠、断网或退出应用仍可能中断任务。此设置只作用于桌面端。

在 macOS 上，将 `HARNESS_TEST_CHROME` 设为 Chrome for Testing 应用包内的可执行文件路径，运行 `pnpm test:desktop` 即可包含真实扩展测试。测试使用临时浏览器配置和本地网页，由模拟模型服务发出工具调用，交替读取 Chrome 和 Electron 页面。`test:desktop` 列表还包含 `tests/steering.test.mjs`、`tests/runtime.test.mjs`、`tests/runtime-desktop.test.mjs`、`tests/archived-sessions.test.mjs` 以及 `package.json` 中的其他桌面测试。协议、取消和重放测试在 `tests/runtime-protocol.test.mjs`。真实模型测试必须单独设置 `HARNESS_TEST_LIVE_MODEL=1`，会消耗模型额度。

点击输入框上方或侧栏的工作区名称，选择「不在项目中工作」，就能直接聊天、上传文件并使用工具。所有项目外聊天统一存放在 `~/.harness/workspaces/` 下。空白聊天复用隐藏的草稿区，开始工作时自动创建会话子目录。关闭或归档会保留文件。删除最后一个使用该子目录的会话时，目录内的附件和生成文件也会永久删除，请先另存需要保留的文件。在侧栏「无项目」下打开历史聊天，会回到它原来的目录。切换工作区时，草稿和附件留在原处。

桌面端记住上次使用的工作区或「无项目」模式。首次启动还没有工作区时，默认进入「无项目」。也可用 `HARNESS_WORKSPACE="$PWD" pnpm desktop` 打开当前目录。新桌面端读取已有模型设置，添加服务会更新用户配置和默认模型；模型设置中每个已配置服务都有开关，关闭后停用该服务并收起其模型列表，不会删除配置。新会话保存在 `~/.harness/data.db`，CLI 和旧版 Web 的会话仍保存在 JSONL 中。详见[重构记录](docs/refactor.md)。

在侧栏顶部切换本机工作区，或展开「其他工作区」直接打开其中的会话。切换时保留原工作区的草稿、后台任务和已打开的文件。切换工作区不会取消其他工作区正在运行的任务：忙碌、标记保留或最近使用过（5 秒宽限期）的工作区会被保留；释放空闲工作区前，桌面端会询问该工作区后端是否仍持有运行中的工作（活动任务、调用、进程或 MCP 任务）。用 `⌘N` 新建聊天、`⌘K` 搜索当前工作区会话、`⌘B` 切换侧栏。其他平台使用 Ctrl。在 Git 仓库的普通聊天输入框中，可通过工作区选项查看和切换分支。

选择「新建项目」，填写目标和可选名称。进入项目后，主对话负责拆分工作、汇总进展。点击对话内的任务名或右侧「任务」查看具体会话。子任务提问可以在主对话回答，权限请求需要进入对应任务查看并审批。窄窗口通过标题栏的「任务」打开面板。「更改」按任务列出已加载会话的文件工具改动，打开历史会话后可查看其保存的改动。

「最近聊天」只列出未归入项目的对话。打开普通会话，在标题菜单选择「移动到项目…」即可加入当前工作区的项目或移出。项目名称取自主对话标题。缺少协调者记录的旧分组仍可打开，保留其原有的会话角色。

每轮的思考、工具调用和中间进度默认收在「执行过程」里。标题里的次数按实际执行的工具调用计算，脚本内的调用逐个计入，脚本本身不重复计数，运行中、失败和未完成的调用另外标出，子代理的次数也这样计算。随时可以展开查看调用详情，点击文件名在右侧预览。任务结束时自动收起，重新打开会话时也默认收起。最终回答、待审批操作和提问直接显示。向上滚动会暂停跟随，点击向下箭头回到最新消息。宽屏下打开会话时，右侧摘要显示当前任务跟踪的更改，点击项目行可查看差异。

本轮有文件改动时，回复下方会列出文件、增删行数和新增标记。点击文件名可展开这一轮的差异，点击「查看变更」会在侧栏打开「变更」并定位到这一轮；侧栏还可在轮次选择器里切换其他轮次，或查看整个任务的修改和编辑器保存。多次修改同一文件只算本轮的净变化。卡片和轮次列表跟踪工作区内通过 `write`、`edit` 等文件工具完成的写入，不统计 Bash、外部编辑器或 MCP 的改动。旧会话只有修改前快照时只列文件。二进制文件和超过 2 MiB 的文件不显示文本差异。

从「资料空间」打开工作区，预览报告、审查修改或发布带版本的本地成果。打开的文件可用预览顶部的 × 或文件标签上的 × 关闭，有未保存的修改时会先确认。拖入聊天的普通文件在发送时复制到工作区并引用，也可点击文件名提前上传并预览。交互终端直接在本机执行手动输入的命令，Agent 的 Bash 调用默认需确认，开启完全访问后不再确认。

工作区的「浏览器」支持打开 HTTP(S) 网站。新标签默认使用临时存储，创建前可选择「此项目保留」或「跨项目保留」来保留登录状态。网页直接下载的文件可在「下载管理」里确认保存。

预览本地 HTML 时，在文件预览中点击「在内置浏览器打开」，在地址栏输入 `outputs/index.html`，或直接告诉 Agent「打开 outputs/index.html 并检查按钮」。内置浏览器把工作区内的 HTML 路径和 `file://` 地址转换为隔离的临时预览，支持同目录及子目录的样式、脚本、图片等静态资源。页面可以执行 JavaScript。隐藏文件、符号链接和工作区外的文件不可用。需要后端的应用请使用开发服务器的 HTTP(S) 地址。

在 **Standard** 和 **Full** 模式下，直接描述网页任务即可。Agent 优先用内置浏览器测试本地应用、访问公开页面。需要已有登录状态或已分享的标签页时，可以通过[扩展](#chrome)使用本机 Chrome。两者可以在同一轮任务中配合使用，例如「对比我在 Chrome 里分享的线上页面和 localhost:3000」。

在「设置 → 能力」勾选「允许自动使用本机 Chrome」，保存后重新打开工作区。桌面设置 `desktop.chrome` 未指定时沿用用户配置中的 `chrome`，默认关闭。关闭自动使用后，仍可单次指定 Chrome。

- `/chrome 查看我分享的标签页` 或 `/browser 测试本地登录页` 可直接作为第一条消息发送。该轮只提供指定的浏览器工具，下一轮恢复自动选择。
- 单独输入 `/browser` 打开内置浏览器，`/chrome` 查看扩展连接。连接多个 Chrome 实例时，在会话中输入 `/chrome select <实例 ID>` 选择，`/chrome reconnect` 重连。

让 Agent 用内置浏览器打开网页时，当前对话会自动展开浏览器。「跟随 Agent」默认开启，会自动展示后台打开的网页和新发布的成果。关闭后仍会显示 Agent 主动展示的网页。Agent 只能操作本轮创建的临时标签。本轮成功结束后，最后展示的前台标签会留给你继续浏览。点击「接管」暂停后续浏览器操作，点击「交还控制」后继续。交还前请检查页面内容，后续快照或截图可能发给模型。

侧栏的「插件」统一管理技能、MCP 连接器和插件包。输入 `/plugins` 打开全部内容，`/skills` 和 `/mcp` 直接筛选。三类加载开关默认关闭。更改自动应用到当前工作区，正在运行的任务会等本轮结束再更新工具。其他已打开的工作区可点击「重新加载扩展」或使用 `/reload-plugins`。

- **技能**支持添加独立的 `SKILL.md`、逐项停用和填入聊天框。加载目录包括 `~/.harness/skills`、`~/.claude/skills`、`~/.agents/skills`，另读用户的 `.harness/commands` 和 `.claude/commands`。桌面技能不能注册 hooks 或改变权限。
- **MCP 连接器**可编辑或导入用户的 `mcpServers`，查看工具、重试失败连接或停用单个服务。加载已开启时，保存后自动连接。MCP 进程在沙箱外运行，请只添加可信命令。逐项停用记录保存在 `desktopDisabledSkills` 和 `desktopDisabledMcpServers`，仅影响桌面端。
- **插件包**与 CLI 共用加载器和缓存。先选择市场，再预览和安装插件。插件技能与命令需要同时开启「技能」，插件子代理受「能力」中的子代理开关控制。桌面端不加载插件 hooks、MCP/LSP 服务器和 `bin/`，也不读取项目指令、项目技能、插件或代理。

「能力」管理完全访问、子代理和默认工具模式，重新打开工作区后生效。完全访问下，Bash、SSH 和文件修改无需逐条确认，用户的 `permissions` 规则仍然生效。自定义代理从 `~/.harness/agents` 和 `~/.claude/agents` 读取。用户和插件提供的代理均移除自动记忆、后台启动、初始提示和工作树隔离。

桌面端为每个 MCP 服务设置八秒启动总预算，覆盖初始化和工具发现。超时会保留失败状态并清理 stdio 子进程，窗口仍可打开。CLI 保持原有连接超时。

新任务默认使用 **Standard**。**Minimal** 提供 Bash 与后台命令控制，**Standard** 增加文件工具、Code Mode、浏览器、成果、已启用的 Skills、[记忆](#记忆)和历史搜索，**Full** 再提供已启用的 MCP、内置子代理和配置的 SSH 目标。工具模式与权限审批独立，在服务配置重载、历史恢复和分叉后保持。CLI 当前可恢复旧版和 Full JSONL 会话，Minimal 与 Standard 会话需在桌面端继续。

任务运行时可以发送消息。消息先列在输入框上方，模型读到后才进入对话；读到之前可以撤回修改。模型会先回应这条消息再继续工作。消息有两种投递方式：**追加**（Steer，Enter，默认）立即请求边界——前台命令转入后台并返回 `shell_id`，脚本停在该命令处，未完成的模型请求在 1 秒宽限期后放弃并带上消息重新请求；**排队**（Queue，Option+Enter，其他平台 Alt+Enter）等当前工具批次或回复结束后的自然边界。已经发出的其他操作仍可能继续。停止会取消当前轮次、终止前台进程组、修复历史并保留未读的排队消息；后台命令保留到显式停止。运行任务菜单显示在途调用和等待原因（权限、资源、容量、追加交接、执行后钩子、等待任务）、后台进程和运行中的 MCP 长任务（`mcp_N`），可停止其中任一项；输入框里的圆环显示上下文占用，并在空闲时手动压缩。侧栏摘要以紧凑图标和状态统计显示子代理进度，展开后可查看每个子代理的详情与停止按钮；子代理状态和对话记录随会话保存，重启后仍然显示。定时任务按工作区隔离，[记忆](#记忆)按仓库隔离。完整模型见[运行时与调度](#运行时与调度)和 [docs/architecture-runtime.md](docs/architecture-runtime.md)。

### 项目历史

项目任务面板中的「搜索历史对话」可搜索当前工作区当前项目未归档会话的原文，支持中文短词。模型在项目中也可以用 `session_search` 和 `history_read` 搜索。移动或删除会话会改变搜索范围。

定时任务支持一次或重复执行，仅在对应工作区后台运行期间触发，沿用正常审批，不唤醒电脑，也不自动启动应用。错过的重复时段合并为一次补跑，上次仍在运行时推迟下一次。领取时段后发生崩溃可能跳过该次。暂停或删除定时任务会阻止未来触发，已经启动的会话需单独停止。

设置中的「能力」页显示本机执行与操作系统命令沙箱状态。用户可通过 `sandbox.enabled` 启用 macOS Seatbelt 或 Linux bubblewrap，交互终端与 MCP 进程有各自的执行边界。SSH 是 Full 模式中的独立远程 Shell 工具，文件工具、预览与检查点继续操作本机。在用户配置中添加目标后重新打开工作区。

```json
{
  "desktop": { "skills": false, "mcp": false, "subagents": true, "plugins": false, "tool_mode": "standard", "full_access": false },
  "ssh": {
    "targets": {
      "build": { "host": "build.example.com", "user": "alice", "directory": "/srv/project" }
    }
  }
}
```

远端需安装 Bash，主机密钥信任及无交互密钥或 agent 认证需先建立。SSH 使用固定 OpenSSH 选项、严格主机密钥检查并关闭转发。本机命令沙箱同样约束 SSH 客户端。当前不提供远端沙箱、文件同步或脱离连接进程的恢复，取消会关闭连接，远端自行脱离连接的进程仍可能继续。

## LLM 网关

在桌面端「设置 → 模型与服务」中，先保存服务，再为它添加模型。服务可以暂时没有模型。点击服务右侧的垃圾桶并确认后，所有项目都会移除该服务的本地配置、模型列表及指向它的模型选择。其他服务上的同名模型不受影响。来自环境变量的服务需在环境中移除。

点击服务旁的铅笔可修改协议、服务地址、鉴权方式、密钥和自定义请求头。服务名用于关联模型，编辑时保持不变。已有密钥和请求头值留空会保留原值。更换域名、端口或 URL 协议时，请重新填写或移除旧凭据。

[OpenCode Go](https://opencode.ai/docs/console/go/#where-can-i-use-it) 官方地址会自动携带每个会话的 `x-opencode-session`。使用中转网关时，可在自定义请求头中将该字段设为 `{{session_id}}`，由 Harness 在发送时替换。手动设置的同名请求头优先。

在[配置](#配置)的 `providers` 下声明网关。每个网关只说一种协议；模型以 `<provider>/<model>` 寻址。

```json
{
  "model": "relay-a/claude-opus-5",
  "subagent_model": "relay-b/gpt-5-mini",
  "providers": {
    "relay-a": {
      "protocol": "anthropic",
      "base_url": "https://relay-a.example.com",
      "api_key": "${RELAY_A_KEY}"
    },
    "relay-b": {
      "protocol": "openai-responses",
      "base_url": "https://relay-b.example.com/v1",
      "api_key": "${RELAY_B_KEY}",
      "headers": { "X-Team": "harness" },
      "models": {
        "gpt-5": { "extra_body": { "reasoning": { "effort": "high" } } },
        "gpt-5-mini": {}
      }
    }
  }
}
```

| 字段 | 说明 |
|---|---|
| `protocol` | `anthropic`（`POST {base_url}/v1/messages`）、`openai-responses`（`POST {base_url}/v1/responses`）或 `openai-chat`（`POST {base_url}/v1/chat/completions`，也可写作 `chat-completions`）；`base_url` 中已有的 `/v1` 不会重复拼接 |
| `api_key` | 以 `x-api-key`（Anthropic）或 `Authorization: Bearer`（OpenAI）发送；可用 `"auth": "bearer"` / `"x-api-key"` 覆盖 |
| `enabled` | 默认 `true`；设为 `false` 后保留该 provider 及其模型配置，但不再用于 `/model`、模型选择器和新请求。桌面端模型设置中有对应开关，关闭后自动收起模型列表 |
| `headers` | 额外的请求头。请求带有 `User-Agent: harness/<version>`，同时服务多个 agent 的网关（比如 magpie）据此把 harness 的用量单独统计；在这里设置 `User-Agent` 会替换它 |
| `max_tokens` | 输出上限：顶层、按 provider 或按模型设置 |
| `context_window` | 模型的上下文窗口（token 数）：顶层、按 provider 或按模型设置；会话在窗口占满前会被[压缩](#上下文压缩)。不设置时，常见模型用它们自己的窗口（Claude Opus 4.6 及以后、Sonnet 4.6 及以后、Haiku 5.5 和 Fable 为 1M；更早的 Claude 模型为 200k；GPT-5 为 400k；网关加了前缀如 `anthropic/claude-…` 也能识别），其他模型为 `200000`；网关允许的更小时请手动设置 |
| `effort` | 顶层或按模型设置：`low`、`medium`、`high`、`xhigh` 或 `max`。以 Anthropic 的 `output_config.effort`、OpenAI Responses 的 `reasoning.effort` 或 Chat Completions 的 `reasoning_effort` 发送（DeepSeek 模型不发送，因为它们会拒绝该参数；此时可用 `extra_body` 设置）；`extra_body` 仍可覆盖它，例如对不支持 effort 的模型用 `{"output_config": null}` |
| `extra_body` | 合并进每个请求体，也可按模型设置；`null` 会移除默认键，例如对不支持自适应思考的模型用 `{"thinking": null}`，或对拒绝加密推理的网关用 `{"include": null}` |
| `multimodal` | 按模型设置，默认 `true`：该模型是否接受图片和 PDF。设为 `false` 后，用户发送的图片/PDF 会被拦截并提示；工具返回的图片/PDF 在请求里替换为文字占位。桌面端添加模型时可设置上下文长度、最大输出、思考和多模态支持 |
| `fallbacks`、`eager_input_streaming` | 仅 Anthropic 的 API 特性；`api.anthropic.com` 默认开启，网关默认关闭 |
| `advisor` | 仅 Anthropic：设置了顾问时请求带上 [advisor](#顾问advisor) 工具。`api.anthropic.com` 默认开启，网关默认关闭（网关可能不转发它） |
| `tool_result_media` | 仅 Anthropic：工具返回的图片和 PDF（`read`、MCP 工具）放在 `tool_result` 里。`api.anthropic.com` 默认开启；网关默认关闭，此时它们放在同一条消息里、紧跟工具结果之后，因为很多网关会丢掉工具结果里的图片 |
| `prompt_cache` | Anthropic 提示词缓存，默认开启：会话末尾的自动断点，加上系统提示词上的一个断点，这样它之前的消息发生变化时（[压缩](#上下文压缩)、`/rewind`、`/clear`、同一项目里的新会话），以及同类型的每个子代理，仍然从缓存读取工具和系统提示词。OpenAI provider 的请求会像 Codex 一样带上会话 id 作为 `prompt_cache_key`，让请求落到缓存了其前缀的机器上；对 `api.openai.com` 默认开启，对网关默认关闭，因为网关可能拒绝不认识的参数 |
| `prompt_cache_ttl` | 仅 Anthropic：缓存在最后一次使用后保留多久，`5m`（默认）或 `1h`。写入 1 小时缓存的价格是输入价的 2 倍而不是 1.25 倍，常在 5 分钟到 1 小时之间停顿时更划算 |
| `gzip` | 用 gzip 压缩 1 KiB 及以上的请求体；`api.anthropic.com` 默认开启，网关默认关闭，因为很多网关不接受 |
| `tool_search` | 仅 Anthropic：MCP 工具定义会占上下文窗口十分之一以上时，把它们[延迟加载](#延迟加载的工具)到 `tool_search` 工具之后。`api.anthropic.com` 默认开启，网关默认关闭；某个模型对这样的请求返回 HTTP 400 或 422 时，会把所有工具完整发送再试一次，成功的话这个模型在本次运行剩下的时间里都这样发送（同一 provider 的其他模型仍会延迟加载） |
| `models` | 按模型的覆盖项；列出的模型会显示在 `/model` 和 Tab 补全中 |
| `sync` | `harness provider sync` 列出网关的哪些模型：`{"include": [...], "exclude": [...]}`，模式中 `*` 匹配任意一串字符（包括 `/`），`?` 匹配一个字符，不区分大小写；模型匹配某个 `include` 模式（没有 `include` 时匹配所有）且不匹配任何 `exclude` 模式时才会列出。命令的 `--include` / `--exclude` 会保存到这里 |
| `price` | 按模型设置：每百万 token 的美元价格，`{"input": 1.25, "output": 10, "cache_read": 0.125}`（也可设 `cache_write`；默认缓存读取为输入价的十分之一、写入为 1.25 倍，1 小时缓存为 2 倍），用于 `/usage` 显示的费用估算。Claude 模型内置了官方价格 |

临时性失败的请求（连接失败或断开、HTTP 408、409 或 5xx、回复中途断开）最多重发 3 次，分别等 1、2、4 秒；API 过载或限流（HTTP 429、529，或流中出现这类错误）最多重发 10 次，等待时间翻倍直到 1 分钟，总共约 5 分钟。每次等待会随机缩短至多四分之一，避免同时失败的众多客户端同时重试。响应带 `retry-after`（或 `retry-after-ms`）头时按它等待；超过 10 分钟的不等。每次重试都会显示一行 `↻` 和原因。

`base_url`、`api_key` 和 `headers` 中的 `${VAR}` / `${VAR:-default}` 会从环境变量展开。没有已知 provider 前缀的 spec 视为当前 provider 上的一个模型，因此包含 `/` 的网关模型名（如 `openai/gpt-5`）同样可用。

`harness provider` 在命令行中修改这些配置（REPL 中的 `/provider …` 作用相同，并让当前会话立即改用新配置；模型所在的 provider 还在时保持原模型）：

```sh
harness provider add relay-b       # 询问协议、base URL、API key 和模型；给出选项则跳过提问：
harness provider add relay-b --protocol openai-responses --base-url https://relay-b.example.com/v1 \
  --api-key '${RELAY_B_KEY}' --model gpt-5 --model gpt-5-mini
harness provider model add relay-b/gpt-5 --context-window 400000 --effort high --default   # 另有 --max-tokens
harness provider default relay-a/claude-opus-5
harness provider sync relay-b --include 'gpt-*' --exclude '*-mini'   # 列出它的 /v1/models 给出的模型
harness provider list              # 另有：remove <name>、enable <name>、disable <name>、model remove <provider>/<model>
```

对已有的 provider 执行 `add` 只修改选项给出的部分（不带选项时重新逐项询问，直接回车保留原值）。密钥按输入原样保存，所以写 `${VAR}`（在 shell 中用单引号）可以不把它写进文件；`--api-key ''` 表示不设密钥。没有可用的默认模型时，`add` 把它的第一个模型设为默认模型。每次修改后，如果配置还不能使用（例如没有默认模型），会说明原因。

`sync` 向网关请求模型列表（`GET {base_url}/v1/models`，带上该 provider 的密钥和请求头；网关像 Anthropic API 那样分页时逐页读取），并把它们设为该 provider 列出的模型：已列出的模型保留原有设置；没有 `context_window` 的模型取列表给出的值（`context_window`、`context_length`、`max_input_tokens` 或 `top_provider.context_length`），除非该 provider 为所有模型统一设置了 `context_window`；网关不再提供的模型会从列表中移除，若 `model` 或 `subagent_model` 是其中之一会给出警告。`--include` 和 `--exclude`（可重复）筛选列表，并保存为该 provider 的 [`sync`](#llm-网关)，之后不带选项的 `sync` 沿用同样的筛选；筛选后一个模型都不剩时不做任何修改。在 REPL 中，`/provider sync <name>` 或面板中的 *Sync models* 作用相同。

汇集多个订阅、同时提供两种协议的本地网关（例如 magpie），可以配成同一地址上的两个 provider，各自同步适合其协议的模型：

```sh
harness provider add magpie --protocol anthropic --base-url http://127.0.0.1:3425 --api-key ''
harness provider sync magpie --exclude 'codex/*'
harness provider add magpie-openai --protocol openai-responses --base-url http://127.0.0.1:3425/v1 --api-key ''
harness provider sync magpie-openai --include 'codex/*'
```

会话中途可用 `/model <provider>/<model>` 直接切换模型，或输入无参数的 `/model` 并回车打开模型面板：第一行显示主模型和子代理默认模型，Tab 切换列表设置的是哪一个，↑/↓ 选择模型（模型多到一屏放不下时可输入文字筛选；Enter 采用高亮的模型，仅筛选不会改变设置），←/→ 调整共同的会话 effort（`auto`、`low`、`medium`、`high`、`xhigh`、`max`）。列表下方显示 effort、协议以及配置的上下文/输出上限；Enter 一次应用所有预览修改，Esc 放弃修改，仅影响本次会话。子代理默认模型可设置为跟随主模型，也可独立选择；代理自身指定的模型仍优先，已有子代理保留原模型。重定向输入时仍打印 provider、模型列表和实际生效的设置。`/effort <level>` 修改本次会话剩余部分的推理强度（`/model` 切换后保留），`/effort auto` 恢复为配置值。历史始终以 Anthropic 形式保存，请求 OpenAI 时再转换：Responses 使用 `function_call` / `function_call_output`、`input_image`、`input_file`，请求无状态（`store: false`），推理项以其加密内容重放；Chat Completions 使用 `tool_calls` / `tool` 消息、`image_url`、`file`，不回放推理。如果 Responses 网关不提供加密内容，DeepSeek 模型之前的推理会以明文传回，否则它每次调用工具后都要从头规划。绑定模型的块（Anthropic thinking、OpenAI reasoning）只会发回产生它们的那个模型。子代理可以通过 `subagent_model` 或代理自身的 `model` 使用不同的网关。

## 顾问（Advisor）

顾问对应 Claude Code 的 `/advisor`：主模型在关键节点（确定方案前、错误反复出现时、宣布任务完成前）咨询的第二个模型，通常更强。它基于 Anthropic API 的服务端 advisor 工具（beta `advisor-tool-2026-03-01`）：请求中带上 `{"type": "advisor_20260301", "name": "advisor", "model": …}`，由模型决定何时调用，API 让顾问读完整个会话（包括所有工具调用和结果），再把建议交回主模型继续。例如用 sonnet 当主模型、opus 当顾问，日常工作按 Sonnet 的价格完成，关键判断交给 Opus。

```sh
harness --advisor opus                  # 仅本次运行
```

```json
{ "advisor_model": "opus" }
```

- **设置**：配置中的 `advisor_model`、`$HARNESS_ADVISOR_MODEL`，或只对本次运行生效的 `--advisor MODEL`（优先级最高）；`off` 表示关闭。`/advisor` 打开选择面板；`/advisor <model>` 和 `/advisor off` 设置本会话的顾问，并保存为配置中的 `advisor_model`。别名有 `fable`（`claude-fable-5-2`）、`opus`（`claude-opus-5-5`）、`sonnet`（`claude-sonnet-5-5`）和 `haiku`（`claude-haiku-5-5`）；也可以写任意模型 ID，按原样发送。单独输入 `/advisor` 会显示当前顾问以及是否生效；`/model` 和启动横幅也会显示。
- **何时调用**：只靠工具自带的描述，模型在编码任务中调用顾问偏少，所以按 Anthropic advisor 文档的建议，主模型是 Sonnet 时会告诉它何时咨询（摸清情况后、动手做实质工作之前，卡住或想换思路时，宣布任务完成之前）并认真对待建议；是 Haiku 时用文档为它准备的更严格的一段（第一次改动之前必须先咨询）；是 Opus 或 Fable 时什么都不加，因为文档发现 Opus 自己就会以合适的频率调用，并建议不要默认添加指引。这段话在顾问开始生效时放进下一条消息，而不是系统提示词（系统提示词为提示词缓存保持不变）；顾问不再生效时（`/advisor off`、换成它无法咨询的模型）也会告诉模型，`/clear` 或压缩之后会重新告知。子代理只依据工具自带的描述。
- **搭配**：与 API 的检查一致，顾问必须不弱于被咨询的模型：Opus 5 / 5.5 接受 Fable 或 Opus 5 / 5.5 作顾问，Sonnet 5.5 接受 Fable、Opus 5 / 5.5 或 Sonnet 5.5，Fable 5.2 只接受 Fable 5.2，Haiku 4.5 可以被咨询但不能当顾问。不符合的搭配或 harness 不认识的模型不会带上顾问，`/advisor` 会说明原因。子代理继承顾问，并按自己的模型检查搭配。
- **适用范围**：仅 Anthropic provider，`api.anthropic.com` 默认开启。能把请求原样转发给 Anthropic API 的网关需要在 provider 上设置 `"advisor": true`。如果 API 拒绝顾问（HTTP 400 且错误提到 advisor），请求会去掉顾问重发并给出警告；重发成功的话，本次运行中该模型之后的请求也不再带它。
- **会话中的显示**：顾问阅读期间状态栏显示 `Advising (model)…`（响应在此期间暂停），之后显示 `● advisor(model)` 和 `⎿ Advisor reviewed the conversation`；咨询失败时显示 `Advisor unavailable (<error_code>)`，模型不带建议继续。较新的顾问模型返回加密的建议，只有主模型能读；明文建议（较早的顾问模型）显示在调用下方和 Ctrl+O 中。`stream-json` 会输出 `advisor`、`advisor_result` 和 `advisor_refused` 事件，桌面端也会在任务中显示。
- **费用**：每次咨询都会按顾问模型的价格读取整个会话。顾问的 token 单独统计（`usage.iterations`），`/usage` 将其列在顾问模型名下；上下文大小取主模型最后一次请求的值，所以咨询不会让压缩提前。顾问的内容块保留在历史中，只发回调用它的模型；换成其他模型时，明文建议转为文本，加密建议则不发送。Prompt hook 提问时不带顾问。

## 用 `@` 附加文件

用 `@` 提及一个路径，其内容会附加到你的消息中，模型无需工具调用即可看到：

| 提及方式 | 附加内容 |
|---|---|
| `@src/main.rs` | 该文件，带行号（前 2000 行） |
| `@src/main.rs#L10-20` / `#L10` | 仅那些行 |
| `@src/` | 目录列表 |
| `@screenshot.png`（png/jpg/gif/webp） | 图片 |
| `@spec.pdf` | PDF 作为文档 |
| `@report.docx` / `@budget.xlsx` / `@deck.pptx` | 带行号的提取文本（标题、段落、表格、含公式与缓存值的单元格、幻灯片及图表和备注） |
| `@"name with spaces.txt"` | 带引号的路径 |

Office 文件（Word、Excel、PowerPoint，以及旧格式/OpenDocument 的 `.doc`/`.xls`/`.ppt`/`.odt`/`.ods`/`.odp`/`.rtf`；在安装了 LibreOffice 且沙箱关闭时先转换，开启沙箱时先用 `bash` 转换）同样由 `read` 的原生提取器读取，带行号并支持 `offset`/`limit` 分页；不会把它们标记为已读以便 `edit`/`write` 改写。创建、编辑与验收 `.docx`、`.pptx`、`.xlsx` 和 `.pdf` 交付物时，Harness 内置 `office` 工具（Standard 与 Full 工具模式均可用）、四套 Office 技能规范（`skills/office/{docx,pptx,xlsx,pdf}/SKILL.md`，可通过 `harness office install-skills` 安装为斜杠技能），以及标准 stdio MCP 服务（`harness office-mcp`）。新架构不再局限于硬编码固定模板，而是在 `~/.harness/office` 下托管隔离的 Python（`python-docx`/`python-pptx`/`openpyxl`/`reportlab`/`pypdf`/`matplotlib`）与 Node（`pptxgenjs`/`docx`/`exceljs`）创作运行时及中文/CJK 安全排版助手，并提供一键 `verify`/`render` 质量门禁：自动完成 OOXML 完整性检查、Excel 无头 LibreOffice 公式重算与零错误扫描、PPTX/DOCX/PDF 版式与中文字体审计，并直接返回带编号的视觉拼图供多模态模型快速复核。超过 20 MB 的 PDF，或在 `multimodal` 关闭的模型上读取的 PDF，会退回到用 `pdftotext` 提取文本，而不是发送文档块。提及可以出现在句中且无需空格（`看看@src/main.rs的代码`）；尾部标点会被忽略。只有真实存在的路径才会被附加，紧跟在电子邮件风格字符之后的 `@` 会被原样保留，因此 `me@example.com` 仍是普通文本。在 REPL 中，输入 `@` 会在提示符下方打开文件菜单：先列出当前目录，然后随输入搜索项目文件（git 仓库中是 `git ls-files` 的输出，仓库外则遍历目录），最佳匹配优先（路径前缀、文件名、子串，然后模糊匹配）。↑/↓ 选择，Tab 或 Enter 填入路径，目录会保持打开以列出其中条目。被 git 忽略的条目默认隐藏，除非你输入到该目录里（`@target/`）。附加的文本文件会计入已读，满足 `edit` 和 `write` 工具的要求（只附加部分内容时，即按行范围或超过行数上限，只满足 `edit`）。REPL 还会在 `~/.harness/history` 中保存行编辑历史。

### 粘贴图片

在 REPL 中，Ctrl+V 粘贴剪贴板里的图片，例如截图。macOS 上同样是 Ctrl+V，因为 Cmd+V 归终端所有，而终端只会粘贴文本。图片在提示符中显示为 `[Image #1]`，只要这个占位符还在消息里，图片就会随消息发送，删掉占位符即不发送该图片。编号在整个会话中延续，因此之后的消息可以回头引用 `[Image #1]`。在 Finder 或文件管理器中复制的文件会粘贴为指向其路径的 `@` 提及；剪贴板中没有图片时，提示符下方会给出说明。

macOS 通过 `osascript` 读取剪贴板（应用放入的任意图片格式均可）。长边超过 2576 像素的图片会缩小到该尺寸，反正 API 也会缩小；缩小后仍超过 3.75 MB（base64 后 5 MB，即 API 的上限）的图片以 JPEG 发送。Linux 上由 `wl-paste` 或 `xclip` 原样提供 PNG、JPEG、GIF 或 WebP 图片，上限相同。

## REPL

助手的 Markdown 在流式输出时即时渲染（逐行；表格在完整后对齐）。工具调用显示为 `● bash(cargo test)` 并带有结果的前几行，前台子代理的调用列在其 `agent` 调用之下，后台子代理结束时显示一行，并有旋转指示器显示正在运行的内容。每轮结束时显示耗时、输出 token 数和上下文大小。当 stdout 不是终端时，文本按原样输出，没有样式和摘要；一次性模式下错误输出到 stderr，退出码非零。

交互式终端启动后会占满当前屏幕，对话从顶部开始，shell 和对话输出保留在终端原生滚动历史中。输入框夹在两条横线之间，在等待输入和模型运行期间都固定在底部；命令和文件菜单在输入框下方展开，输入框会向上让出空间。文本换行、光标、菜单和窗口缩放由同一个渲染器处理，设置 `NO_COLOR` 也只关闭颜色，仍保留布局。终端 Reset 或 Clear Buffer 后，下一次编辑、缩放或运行状态刷新会恢复布局。模型工作时输入的内容会进入这个输入框：按 Enter（追加/Steer）后，这条消息列在输入框上方，直到模型在下一个边界拿到它；Steer 会立即请求边界——正在运行的前台命令转入后台并返回 `shell_id`，脚本停在该命令处，未完成的模型请求在 1 秒宽限期后放弃并带上消息重新请求；如果模型正在写回答，它会继续而不是结束本轮。尚未读取的消息可按 ↑ 取回；桌面端还可用 Option+Enter（其他平台 Alt+Enter）排队并提供撤回按钮。`@路径` 提及、Ctrl+V 以及命令和文件菜单在这里同样可用；历史只在提示符处可用。不改动对话的 `/命令` 会立即在本轮旁边执行，与 Claude Code 一样：`/model`、`/effort`、`/advisor`、`/permissions`、`/help`、`/skills`、`/tools`、`/mcp`、`/agents`、`/tasks`、`/stop` 和 `/sandbox`（未知命令也会立即提示）。它们的面板显示在输入框的位置，本轮期间结束时面板仍保持打开；此时选定的模型或 effort 从下一条消息开始使用，一轮内的请求始终使用同一个模型。其他命令（`/clear`、`/compact`、`/rewind`、`/usage`、`!命令`、技能等）会等本轮结束再执行。想改主意时，在输入框第一行按 ↑（有排队消息时空输入框会给出提示）：模型尚未拿到的消息会回到输入框中、排在你已输入的内容之前，可以修改后重新发送，与 Claude Code 一样。如果中断本轮，模型尚未拿到的消息会回到输入框中；本轮结束后，输入框里剩下的内容仍会保留在提示符中。

每个已完成的工具调用会与自己的结果相邻显示，同一批并发调用多次使用同名工具也能明确对应。正常对话默认只显示简短预览。按 Ctrl+O 或执行 `/output`，可连续浏览展开的整段会话：用户问题、思考、回复和所有保留的工具结果放在一起，命令下方直接显示输出。按 `i` 或 Tab 显示/隐藏完整 JSON 输入与 Call ID；↑/↓ 或 `j`/`k` 逐行滚动，PgUp/PgDn 或空格/`b` 翻页，Home/End 或 `g`/`G` 跳到开头/末尾，按 `/` 输入关键词并回车搜索，`n`/`N` 查找下一处/上一处。搜索输入中 Esc 取消搜索；其他时候 Esc、`q` 或 Ctrl+O 关闭视图。打开时定位到底部并跟随新输出，向上滚动后暂停跟随，按 `G` 恢复；操作提示固定在屏幕底部。模型运行期间同样可用，不会提交或丢弃输入草稿。`/resume` 恢复已保存的会话内容，`/clear` 清空视图。完整文本仍受工具自身的输出上限约束，例如 `bash` 最多返回 30,000 字节（见[大输出](#大输出)）；图片和文档附件在此文本视图中只显示说明。

模型遇到重要选择或缺失的需求时，可以调用 `ask_user_question`，让你直接选择后继续当前任务。交互式 REPL 会用问题面板替换输入框：先是问题，然后是带编号的选项，说明显示在各自标签下方，最后一项（“Type something.”）用于自定义回答。↑/↓ 或 Tab 切换选项，Enter 提交，直接打字切到自定义回答；回答之后显示在会话中该调用的下方（`⎿ Answered: …`）；Esc 取消且不做选择，Ctrl+C 中断当前轮。长问题和说明用 PgUp/PgDn 滚动查看，原来未发送的草稿会保留。每次工具调用问一个问题，提供 2–6 个选项，或者只收自由文本；始终可以自定义回答。终端把同时到达的问题（包括子代理的问题）逐个显示。桌面端在会话中把问题显示为一张卡片：带编号的选项及其说明，加一个用于自定义回答的“其他回答”输入框（按 1–N 选择，Enter 提交）；回答后卡片只保留问题和答案。刷新页面后仍可回答等待中的问题。此功能独立于工具审批，默认 `bypassPermissions` 和规划模式下均可用。一次性/JSON 运行或重定向输入时立即返回 `unavailable`，由模型在回复里说明问题；取消或无法交互都不代表同意。

交互面板显示在输入框的位置，外形也与输入框一致：一条带面板标题的横线（长列表或长文本还会在右侧标出当前滚动位置）、内容、一条横线，最后一行只列出此刻有用的按键。宽度足够时每项的说明显示在名称旁边，放不下时在列表下方完整显示选中项的说明；名称前的标记表示当前生效的选项（`✓`）或状态（`●` 开启/运行中，`✗` 失败，`○` 关闭）。↑/↓（或 PgUp/PgDn）选择，Enter 确认，→ 或 Tab 在该项还有更多内容时展开详情（↑/↓ 滚动，Esc 或 ← 返回），Esc 取消或返回。一屏放不下的列表可以滚动，并按输入的文字筛选；较短的列表不提供筛选。无参数的选择类命令会打开这样的面板：`/effort`、`/advisor`、`/permissions`、`/resume`、`/rewind`、`/stop`、`/provider` 和 `/plugins`。`/help` 显示命令，按 Tab 切换到快捷键；它和 `/skills` 可将选中的命令填入输入框，便于补充参数后执行。`/tools`、`/agents`、`/mcp` 和 `/tasks` 打开可浏览的列表，Enter 展开选中项的详情；`/usage`（用进度条显示上下文占用，并按模型列出 token）和 `/sandbox` 是只读页面。没有可显示的内容时 `/stop`、`/tasks` 和 `/skills` 只给出提示；`/rewind` 仅在代码有改动且可以恢复时提供恢复代码的选项。带参数的命令和重定向输入改为逐行打印；命令做了什么、或为什么没做，显示在命令行下方的 `⎿` 之后。`/clear`、`/compact`、`/init`、`/reload-plugins` 和 `/exit` 继续直接执行。

| 命令 / 按键 | 说明 |
|---|---|
| `/help` | 浏览命令（Enter 将选中的命令填入输入框），按 Tab 查看快捷键 |
| `/model [spec]` | 设置主模型、子代理默认模型及 effort，或直接切换主模型到 `<provider>/<model>` |
| `/provider [子命令]` | 打开 provider 管理；`/provider add`、`remove`、`model add`、`model remove`、`sync`、`default` 与 `harness provider` 相同，并立即生效（见 [LLM 网关](#llm-网关)） |
| `/effort [level]` | 交互选择推理强度，或直接设置为 `low`、`medium`、`high`、`xhigh`、`max`；`auto` 恢复为配置值 |
| `/advisor [model\|off]` | 选择[顾问](#顾问advisor)，或直接设置（`opus` 等别名或模型 ID）或关闭；保存到配置中 |
| `/clear` | 开始新会话 |
| `/compact [重点]` | 总结会话以腾出上下文（见[上下文压缩](#上下文压缩)）；`重点` 指定摘要要特别保留的内容 |
| `/resume [id]` | 继续当前目录下之前的会话（见[恢复会话](#恢复会话)） |
| `/fork [id]` | 把当前会话或指定已保存会话复制成一个新会话；不切换当前会话，打印新会话的 id（见面板外的说明） |
| `/rewind` | 回到之前某条提示之前，恢复代码、对话或两者（见[回退](#回退)） |
| `/memory` | 查看[记住的内容](#记忆)和文件位置；`/memory tidy` 让模型提出整理方案，`/memory on`、`/memory off` 开关记忆 |
| `/init [说明]` | 让模型编写项目的 `AGENTS.md`，已有时改进它（见[项目说明](#项目说明)） |
| `/usage` | 按模型显示 REPL 启动以来用掉的 token（请求数、输入、缓存读取与写入、输出；包括子代理和上下文压缩，`/clear` 和 `/resume` 后不清零）、已知[价格](#llm-网关)的模型大约花了多少钱，以及当前会话大约占用了多少上下文窗口 |
| `/tools` | 浏览工具；Enter 显示完整说明和输入参数 schema |
| `/output` | 浏览展开的整段会话；运行中也可按 Ctrl+O |
| `/skills` | 浏览技能，Enter 将调用命令填入输入框 |
| `/agents` | 浏览子代理类型、模型、权限和工具 |
| `/tasks` | 列出本会话启动的子代理（ID、状态、模型、工具调用次数、耗时、运行中子代理最近的一次调用）和[后台命令](#后台命令) |
| `/stop [id]` | 选择一个或全部运行中的任务停止；指定 ID 时直接停止对应子代理或后台命令（`shell_1`）（见[子代理](#子代理subagents)） |
| `/mcp` | 浏览 MCP 服务器：是否连接成功、其工具和日志文件 |
| `/plugins [子命令]` | 打开插件管理；`/plugins update` 拉取它们的最新版本，`/plugins install`、`uninstall`、`enable`、`disable`、`configure`、`marketplace …` 与 `harness plugin` 相同（见[插件](#插件plugins)） |
| `/reload-plugins` | 从配置重新加载插件、技能、命令、代理和 hook，供下一个会话使用：当前会话还是空的则立即生效，否则从 `/clear` 或 `/resume` 起生效 |
| `/sandbox` | 显示沙箱允许的操作（见[沙箱](#沙箱)） |
| `/permissions [模式\|rules]` | 选择[权限模式](#权限)、直接设置（`/permissions plan`），或列出规则 |
| `!命令` | 自己运行 `命令`，与模型的 `bash` 相同（开启沙箱时在沙箱中，但不受“禁止自行修改文件”的规则限制）；输出会显示出来，并随你的下一条消息交给模型。命令通过会话运行时登记并取得工作区资源，等待最终结果或 Ctrl-C，后台资源冲突会快速反馈 |
| `/btw <问题>` | 就当前会话问一个旁支问题：模型根据已知信息回答，不调用工具，问题和回答都不会留在会话中。只发一次前缀相同的请求，所以会命中提示词缓存 |
| `/copy [n]` | 把模型最后一条（或倒数第 `n` 条）回复复制到剪贴板：用 `pbcopy`、`wl-copy`、`xclip` 或 `xsel`，都没有时通过终端（OSC 52，终端允许时通过 SSH 也能用） |
| `/export [文件]` | 把会话写成 Markdown 文件（默认 `harness-<会话>.md`）：提示、回复，以及每个工具调用和其结果的开头 |
| `/<skill> [args]` | 直接运行一个技能（一次性模式同样可用：`harness /greet Bob`） |
| `/exit`、`exit`、Ctrl-D | 退出（`exit` 或 `quit` 仅在单独占一行时生效） |
| Esc | 中断运行中的轮次，同 Ctrl-C |
| Esc Esc | 在空的提示符下：`/rewind` |
| Shift+Tab | 切换到下一个[权限模式](#权限)：default、accept edits、plan、bypass permissions |
| 一轮运行期间按 ↑ | 把模型尚未拿到的排队消息取回输入框，以便修改 |
| Ctrl-C | 中断运行中的轮次：前台命令及其进程组被终止，后台命令继续运行（用 `/stop` 停止），未读的排队消息回到输入框，并告知模型请求已被中断（已完成的调用带上它们的结果，并说明哪些没完成）。在提示符处连按两次退出 |
| 行尾 `\`、Alt+Enter | 在新行继续这条消息；终端能发送独立键序列时也支持 Shift+Enter |
| `/` | 在提示符下方打开命令菜单；随输入收窄，↑/↓ 选择，Tab 填入，Enter 运行。执行 `/model` 设置主模型、子代理模型及 effort；`/model ` 也可补全模型 |
| `@` | 打开文件菜单（见[用 `@` 附加文件](#用--附加文件)） |
| Ctrl+V | 粘贴剪贴板中的图片（见[粘贴图片](#粘贴图片)） |
| Ctrl+O | 打开/关闭展开的会话视图，模型运行期间同样可用 |

### 状态栏

[配置](#配置)中的 `statusLine`（[Claude Code 的格式](https://code.claude.com/docs/en/statusline)）会在输入框下方显示一行你自己定义的内容：

```json
{ "statusLine": { "type": "command", "command": "~/.harness/statusline.sh" } }
```

每次提示符打开时运行这个命令：通过 `sh -c` 在工作目录中运行，与 hook 一样不在沙箱中，stdin 收到 JSON：`session_id`、`transcript_path`、`cwd`、`model`（`id`、`display_name`）、`workspace`（`current_dir`、`project_dir`）、`version`、`effort`、`context_window`（`context_window_size`、`used_tokens`、`used_percentage`）和 `cost`（`total_input_tokens`、`total_output_tokens`）。显示它 5 秒内输出的第一行，保留颜色；命令失败时不显示。例如 `jq -r '"\(.model.display_name) · \(.context_window.used_percentage)% context"'`。

## 命令的环境

每条 `bash` 命令都在工作目录中新起一个 `bash -c` 进程运行，所以 `cd`、`export`、`source` 只对这一条命令有效。启动一条命令只需几毫秒（`/sandbox` 会显示沙箱额外增加的开销），与一次模型请求相比微不足道，因此不使用常驻 Shell：命令可以并发执行，超时只会杀掉这条命令及其启动的进程，一条命令的改动也不会影响后续命令，或其他子代理、桌面任务的命令。

`bash -c` 不读取任何启动文件，所以 harness 启动时会在后台运行一次你的登录 Shell（`$SHELL -l -i -c 'env -0'`，在 home 目录中运行，不连接终端），并把它最终得到的环境变量交给每条命令：例如 nvm、pyenv、conda 或 Homebrew 在 `~/.profile`、`~/.bashrc` 或 `~/.zshrc` 中设置的 `PATH`，以及 `JAVA_HOME` 之类的变量；即使 harness 不是从这样的 Shell 启动的也一样。第一条命令会等待它完成，最多 5 秒；如果失败或超时，命令就使用 harness 自身的环境，并在第一条命令的结果中说明原因。设置 `"shell": {"snapshot": false}` 可以关闭这个功能。MCP 服务器、语言服务器和 hooks 仍使用 harness 自身的环境。

命令继承 harness 的环境变量，但 harness 自己发送的凭据除外：`ANTHROPIC_API_KEY`、`ANTHROPIC_AUTH_TOKEN`、`OPENAI_API_KEY`、`HARNESS_WEB_TOKEN`，以及 providers 的 `api_key`、`headers` 和 MCP 服务器的 `headers` 中以 `${VAR}` 引用的变量。这样仓库里的脚本就读不到它们（在开放网络时也就无法把它们发出去）。MCP 服务器 `env` 中引用的变量会保留，因为 `gh` 这类工具常常共用它们。如果确实要让命令拿到其中某个变量：

```json
{ "shell": { "keep_env": ["OPENAI_API_KEY"], "snapshot": true } }
```

### SSH

命令里的每次 `ssh` 都会建立一条新连接：密钥交换加认证，即使连本机也要 0.2 秒，连远端机器要几秒。OpenSSH 可以共用一条连接（之后每条命令约 10 毫秒），在 `~/.ssh/config` 中加入：

```
Host *
  ControlMaster auto
  ControlPath ~/.ssh/cm-%C
  ControlPersist 10m
```

这样第一次 `ssh` 某台主机后，会留下一条主连接运行 10 分钟，之后的 `ssh` 都通过它的 socket 走。在 Linux 上开启[沙箱](#沙箱)时，命令启动的主连接会随命令一起结束（命令所在的 PID 命名空间被回收），所以要在 harness 之外自己启动它：在终端里执行 `ssh -fN myhost`，之后的命令就会复用它。socket 所在目录不能在 `deny_read` 中（如果隐藏了 `~/.ssh`，就把 `ControlPath` 设到别处）。注意，这时即使 `"network": false`，命令也能通过这个 socket 访问该主机，因为这个选项拦的是网络连接，不拦 Unix socket。

命令超时时，harness 杀掉的是本地的 `ssh`，而不是它在远端启动的进程；远端的长任务要在远端用 `timeout` 包一层，或者作为后台命令运行。

## 后台命令

`bash` 加上 `run_in_background: true` 会启动一个持续运行的命令（如开发服务器、watcher 或耗时的构建），并立即返回它的 ID（`shell_1`）。`bash_output` 返回它自上次查看以来的输出（stdout 和 stderr 合在一起，最多返回最新的 30000 字节；最多保留 1 MB）以及它是否仍在运行；`kill_shell` 停止它及其启动的进程。前台 `bash`（或 `ssh`）调用带 `yield_time_ms` 时，到时间后返回 `shell_id` 和当前输出；收到追加消息（Steer）时，正在运行的前台命令也以同样方式转入后台——进程、进程组、沙箱、原超时截止时间和资源守卫都保留，不重新执行命令，也不重新计算超时。自行退出的命令会通知模型，模型空闲时会因此开始新的一轮，与后台子代理的报告相同。后台命令与其他 `bash` 命令一样受沙箱和文件修改规则约束，每个会话最多同时运行 8 个；8 个槽位已满时，等待交接的命令进入 `capacity` 阶段等空位（撤回追加消息会撤销交接），直接启动新的后台命令则会被拒绝。`/tasks` 浏览任务，`/stop shell_1` 停止一个，`/stop` 可选择停止一个或全部任务（会告知模型）；`/clear`、`/resume`、删除桌面任务或退出程序都会杀掉它们。

有限的后台命令默认使用 `background_kind: "task"`。单次 CLI 模式会等待它们和后台子代理收尾后才退出；交互 CLI 和桌面端会区分“等待后台任务”和“完成”。开发服务器、watcher 使用 `background_kind: "service"`，并指定 `resource`（如 `service:web`）；常驻服务不阻止任务进入空闲，但需要单独检查是否就绪。

下一步依赖结果时，调用 `wait_tasks`：`task_ids` 可以混合 shell ID、子代理 ID 和 MCP 长任务 ID（如 `mcp_1`），省略时等待所有运行中的任务；`mode` 为 `any`（任意一个完成）或 `all`（默认，全部完成）；`timeout_ms` 默认 300000，限制在 10000 到 600000 之间。等待会挂起工具，不通过反复请求模型轮询；返回各任务的状态和已结束命令的输出，子代理的报告和 MCP 任务结果紧随其后，在同一次请求中送达。每个结果只交给模型一次。等待超时、收到用户新消息或等待被打断，都不会杀掉后台任务；不再需要时明确停止。`bash_output` 仍用于即时读取增量输出。汇报成功前必须收集并检查必要的结果。

工具结果完成后会及时显示，并按调用 ID 配对；交给模型时仍是一批完整、按调用顺序排列的结果。每个工具声明自己的访问类型：只读工具和只读命令（`WorkspaceRead`）彼此以及和文件编辑并发，文件修改（`File`）只在同一文件上串行，未知写入工具和命令（`Workspace`）在工作区上串行；`Startup` 保护共享启动目录，`Resource` 让命名资源（如 `host:aliyun` 或 `service:web`）串行。后台命令会持有资源守卫直到退出或被停止；命令或文件修改等待后台命令持有的资源约一秒后会被拒绝，并告诉模型资源名、占用者和后台 `shell_id`，建议先做独立工作、用 `wait_tasks` 等待或用 `kill_shell` 停止（或把常驻服务改用 `service` 和自己的 `resource` 重新启动），而不是随那条命令一直挂着。取消等待者会撤销它的排队位置。只有能够与工作区安全并行的任务才应声明其他 `resource`；相同资源的命令会串行。已知目标原文时，`edit` 可直接对当前文件做唯一匹配。前提是代理有无须询问的 Read 权限、没有工具调用前后钩子，也没有尚未展示的子目录指令。批量替换、纯空白匹配和整文件匹配仍需先读。文件自上次读取后有变动时会拒绝编辑，`write` 覆盖已有文件前仍须完整读取。这些锁协调 harness 内的工具，不控制外部程序或未声明的远程资源；不自动推断命令依赖；同时修改文件的子代理可以用 [worktree 隔离](#子代理subagents)分开：每个工作目录是一个独立的工作区，worktree 中的子代理与主代理、其他 worktree 并行运行命令和修改文件，只有修改主检出中的文件，或调用可能改动状态的 MCP 工具（服务器是整个进程共用的）时才需要等待。各 worktree 共用仓库的 `.git`，同时在多个 worktree 里运行 git 命令可能碰到锁文件。

## 运行时与调度

运行任务菜单可单独取消前台调用。轨迹面板的「任务耗时」显示工具排队、执行、资源等待、转入后台和追加消息响应等耗时。SDK 提供 `runtimeEvents()`、`api.runtimeTasks()`、`api.cancelRuntimeTask()`、`api.waitRuntimeTasks()` 与 `api.runtimeMetrics()`。

Web 和桌面服务在 SQLite 中保存运行事件、任务状态和指标。服务意外退出后，重新打开会话可在运行任务菜单里核对中断、查看日志、停止或接管通过身份校验的本地 Bash 命令。接管沿用原进程和超时。系统不会重放工具或沿用未决审批。SSH 和 MCP 远端写入可能已经生效，重试前请先核对。运行日志可能包含敏感输出，保存在本机 `~/.harness/runtime-processes`，每个命令最多 64 MiB，服务启动时清理超过 7 天的闲置日志。SDK 提供 `api.recoverRuntimeTask()` 和 `api.runtimeOutput()`。

运行时把三个生命周期分开：对话推进由 Agent Loop 负责模型请求与历史，任务执行由每个会话的 Runtime 与工具调度器负责，资源所有权由工作区共享的调度器负责。用户、父 Agent 或其他会话都通过运行时与 Agent 对话，而不是直接操作工具或进程。完整模型见 [docs/architecture-runtime.md](docs/architecture-runtime.md)，长期设计见 [docs/p2-runtime-roadmap.md](docs/p2-runtime-roadmap.md)。

- **消息**：`queue` 排队，等当前工作到达自然边界（当前工具批次或回复结束）；`steer` 追加，立即请求边界（前台命令转入后台并返回 `shell_id`，脚本停在该命令处，未完成的模型请求在 1 秒宽限期后放弃并带上消息重新请求）；`stop` 停止，取消当前轮次、终止前台进程组、修复历史并保留未读的排队消息。被追加消息打断的脚本不再接受新的嵌套调用，等待脚本线程退出最多 500 毫秒，已准入的嵌套调用返回结果或后台句柄。后台命令和后台子 Agent 不会因停止轮次被杀掉，需显式停止。尚未读取的消息可以撤回。
- **工具调度**：每个调用先登记，再依次经过 `PreToolUse` 钩子、权限检查、资源准入、实际执行和 `PostToolUse` 钩子；结果完成后立即流式展示，模型收到的是按调用顺序排列的完整结果集合。同批独立工具并行推进，某工具等待权限、资源或慢 Hook 时不会阻塞其他无依赖工具；同一文件的连续编辑保留模型声明顺序（顶层调用、按脚本提交顺序的 Code Mode 嵌套调用，以及 `office` 的 `run`/`pack` 输出文件都在钩子和权限前登记文件声明）。执行后钩子（`PostToolUse`、`PostToolUseFailure`、`PermissionDenied`、`PostToolBatch`，阶段 `post_hook`）运行期间收到追加消息会跳过钩子，保留已执行的结果并附加说明；Hook 边界与执行前准入不设 350ms 宽限期，Steer 到达即立即响应，随后撤回也不会恢复已跳过的 Hook。执行前的等待可撤销（未开始的调用返回未运行结果，不会执行）。同批后续文件写入会等前面的脚本结束，以免抢在脚本动态写入之前。读取仍能并行。
- **中断策略**：工具声明 `Cancel`（read、grep、glob、web、只读 MCP：停止等待并返回中断结果）、`Cooperate`（bash、ssh、code、agent、wait、ask_user_question：在安全边界让出并保留进程或子任务）或 `Finish`（edit、write、有副作用的 MCP：完成已开始操作后返回）。尚未开始的调用直接撤销。
- **进程**：Bash 与 SSH 共用一套进程生命周期。前台进程可通过 `yield_time_ms` 或追加消息交接给后台，保留同一进程组、输出捕获、沙箱、超时截止时间和资源守卫——不重新执行，也不重新计算超时。每个会话有 8 个后台槽位；槽满时交接在 `capacity` 阶段等待空位并重新申请（撤回追加消息会撤销交接），直接启动新的后台命令会被拒绝。后台输出在内存保留最新 1 MB，超过后把完整日志写入私有文件（上限 64 MB）；保留最近 16 条已结束命令。命令自然退出会立即触发运行时变化；用户停止后台命令或 `mcp_N` 会唤醒空闲任务；`wait_tasks` 支持 `shell_N`、子代理和 `mcp_N`。
- **MCP 任务**：只有服务器设置 `readOnlyHint: true` 的工具才算只读，缺少注解按写处理。只读调用可取消：放弃请求时发送 `notifications/cancelled`，只读服务器任务被放弃时发送 `tasks/cancel`。服务器以任务返回的长时间写操作由会话托管为 `mcp_N`：后台轮询 `tasks/get`、继续持有资源守卫，并列在 `runtime.tasks`、`/api/runtime/resources` 和桌面运行任务菜单中；`wait_tasks` 可等待它，`POST /api/tasks/{id}/processes/{shell_id}/stop`（或菜单）可请求取消。取消回执对应 `cancelling`，远端查询失败显示 `unknown` 并退避重试。收到服务端终态前持续持有写锁。脚本中已准入的 MCP 写入可以在脚本结束后转到后台，不会再次提交。
- **资源**：访问类型包括 `Concurrent`、`WorkspaceRead`（只读命令和读取，彼此及与文件编辑并发）、`File`（同一文件串行，不同文件并发）、`Workspace`（未知修改独占工作区）、`Resource`（命名资源串行）和 `Startup`（共享启动目录）。多资源原子申请；冲突请求之间公平排队；取消等待即撤销排队票。被后台持有者挡住约一秒后返回明确冲突错误，给出资源、占用者和 `shell_id`，并建议 `wait_tasks`、`kill_shell` 或先做独立工作，而不是等到命令结束。每个 worktree 是独立工作区；worktree 之间仍共享 `.git`。
- **Runtime API/SDK**：任务摘要带 `runtime.calls`（`phase` 为 `preparing`、`permission`、`resource`、`running`、`finishing`、`capacity`、`waiting`、`post_hook`，并含 `elapsed_ms`、`reason`、资源占用者/持有者/排队状态或等待任务 ID）、`runtime.processes`、`runtime.tasks`（MCP 任务）、`runtime.agents`（活动子代理运行时及其 `wait`）和 `wait`（按 `wait_priority` 返回优先级最高的等待原因，同优先级取最早调用）；`queued` 列出未读消息及其投递方式。每个条目都带身份（`session`、`task`、`agent`、`agent_type`；子代理的 `task` 是父任务数字 ID）。`POST /api/tasks/{id}/messages` 接受 `delivery`，`/messages/{message}/withdraw` 撤回未读消息，`/processes/{shell_id}/stop` 停止后台命令或 `mcp_N`，`GET /api/runtime/resources` 返回调度器和所有运行中 MCP 任务的 `{entries, tasks}`。SSE 还会发送实时 `runtime` 与 `status` 事件（带 `wait` 和 `runtime`）。SDK 提供 `send(..., delivery)`、`withdraw`、`stopProcess`、`resources()`、`cancel`、`RuntimeIdentity`/`RuntimeSnapshot`/`RuntimeWait`/`RuntimeMcpTask`/`RuntimeAgent`/`RuntimeResources`/`Delivery`；桌面端的运行任务菜单（含 MCP 任务）和等待原因由该快照驱动。
- **已知限制**：未知写命令仍可能持有工作区并与后续编辑冲突（现已快速反馈）；已经开始的外部写操作（MCP、SSH 远端）仍可能需要等待完成；`tasks/cancel` 是协作式取消；脚本的动态目标可能延迟同批后续文件写入；后台容量满时需等待或手动停止占用进程；模型请求仍保持单会话串行；同一轮次仍需为每个工具调用形成完整结果（工具可提前返回句柄或中断结果）。

## 大输出

直接调用 `read` 默认预览 120 行或约 12 kB。可用 `offset` 和 `limit` 指定范围，显式指定行数时最多约 256 kB。脚本里的 `tools.read` 默认读取 2000 行，上限同为约 256 kB。太大而无法整个返回的输出（每个 `bash` 输出流、`grep`、`glob` 或 `code` 超过 12,000 字节，`lsp` 超过 30,000 字节，MCP 工具超过 100,000 字节，子代理报告超过上限）不会被直接截断：模型拿到它的前三分之二和后三分之一，所以构建或测试输出的结尾仍然在，中间的说明给出保存全部内容的文件（`$TMPDIR/harness-<uid>/tool-output/`，只有你能读，每个最多 64 MB，一周后删除）。模型可以再用 `read` 或 `grep` 读取需要的部分。`bash` 在命令运行时就写这个文件，内存里只留开头和结尾；stdout 和 stderr 各有各的文件。

## 网页

`web_fetch` 为模型读取公开网页（文档、issue、错误信息的解释），与 Claude Code 的 `WebFetch` 相当，不过它返回网页本身，而不是由小模型对网页作答。HTML 会转成 Markdown，开头是网页标题，去掉脚本、样式、图片、导航和页脚；其他文本（JSON、纯文本、XML）原样返回，其余内容（图片、PDF）会被拒绝。文本按响应头或网页自身声明的字符集（GBK、Shift_JIS 等）解码，未声明时按 UTF-8。`http` 网址会改用 `https` 获取。同一站点内的重定向会跟随，最多 5 次；跳到其他主机的不跟随，而是告诉模型它指向哪里，需要的话再去获取。超过 40,000 字节的网页与[大输出](#大输出)一样，只返回开头和结尾，全文放在文件里；超过 10 MB 的会被截断。请求 30 秒超时。

- 它只访问公开地址：不访问 `localhost`、不带点的主机名、`.local` 主机名，回环、私有、链路本地和共享（100.64/10）地址，也不访问解析到这些地址的公网域名，每次请求和每次重定向之前都会检查。这让模型无法借它访问本机或局域网中的桌面本地 API 服务器或其他服务，但有两点限制：连接时会再解析一次域名，两次解析之间改变答案的域名能绕过；在自己解析域名的代理之后（TUN 代理的 fake-IP DNS 对所有域名都返回 198.18.x.x），这里看不到真实地址。
- 它不修改文件，但网址可能把数据带出去，所以不算只读工具：`default` 模式下会询问，只读子代理拿不到它，plan 模式下也是询问（它属于调研），而不是拒绝。规则按域名写，与 Claude Code 一致：`WebFetch(domain:docs.rs)`、`WebFetch(domain:*.github.com)`；在本会话中允许时，建议的规则是该网页的域名。
- 开启[沙箱](#沙箱)且 `network` 关闭时，它不会获取网页，与命令一样。

`deepseek_search` 和 `deepseek_fetch` 使用 DeepSeek 原生 Search & Fetch API：搜索返回结构化结果，抓取返回 DeepSeek 提取的网页内容。它们是 CLI 和桌面共用的内置工具，不会取代 `web_fetch`。系统提示词会让模型用 `deepseek_search` 搜索网页、用 `web_fetch` 读取已知网址（它失败时再用 `deepseek_fetch`），只有需要用户登录状态或交互的网页才用 Chrome。它们的密钥是一项独立配置，与模型供应商无关：配置文件里的 `"deepseek": { "api_key": "…" }`（桌面端在 设置 → DeepSeek 里编辑），可以写 `${VAR}` 引用环境变量；也可以照旧在环境里设置 `DEEPSEEK_API_KEY`，配置文件优先。总之不要把密钥写进模型可见的 shell 命令，这两种方式都不会漏给它。工具 45 秒超时，并遵守沙箱的网络设置。

## Chrome

`harness --chrome`（或配置中的 `"chrome": true`；`--no-chrome` 表示本次运行不带）让模型获得 `chrome_*` 工具，通过一个扩展在你自己的 Chrome 里操作，做法与 Claude in Chrome 相同。为自动化而启动的浏览器（调试端口、Puppeteer、`chrome-devtools-mcp`）用的是没有你登录状态的新 profile，带着自动化参数和 `navigator.webdriver`，很多网站会把它拦下，或反复要求验证是不是真人；从 Chrome 136 起，默认 profile 上根本无法打开调试端口。通过扩展，模型用的是你正在用的浏览器：你的 profile、登录状态、指纹和网络。

```sh
harness chrome install      # 写出扩展，并把这个 harness 注册为它的 native host
harness chrome status       # 安装了什么，是否有浏览器连着
harness chrome uninstall
```

`install` 把扩展写到 `~/harness-extension`，并向找到的 Chromium 系浏览器注册 native messaging host（Chrome 及其 Beta、Dev、Canary 通道、Chromium、Edge、Brave、Vivaldi、Arc；macOS 和 Linux）。之后每个浏览器做一次：打开 `chrome://extensions`，开启“开发者模式”，点“加载已解压的扩展程序”并选择该目录。此后只要浏览器在运行，扩展就会自己连上。移动了 `harness` 二进制之后要重新执行 `install`；升级后如果 `status` 说扩展不是这个 harness 的版本，也要重新执行（然后点扩展卡片上的重新加载按钮）。

| 工具 | 说明 |
|---|---|
| `chrome_tabs` | 工具能操作的标签页及其 id |
| `chrome_navigate` | 在某个标签页或新标签页（开在你正看着的标签页后面）中打开网址并等待加载完成；`back`、`forward`、`reload` |
| `chrome_close_tab` | 关闭其中一个标签页 |
| `chrome_read_page` | 把页面读成带 ref 的元素列表（`link "Sign in" [ref_<document>7] href="/login"`）：可操作的元素、全部内容，或只要可见文本；`query` 过滤（`a\|b` 表示任一），`ref` 只读某个子树。只靠点击事件才可操作的元素（自定义下拉框的选项）标为 `clickable`；用页面自带字体画出的私用区字符（有些网站故意打乱的价格）会附一条提示 |
| `chrome_screenshot` | 标签页当前显示的内容，或上一张截图中某个区域的放大图（结果里给出换算回整张截图坐标的公式） |
| `chrome_computer` | 鼠标和键盘，按 ref 或截图坐标：点击、悬停、拖拽、`type`、`key`（`ctrl+a`、`Down Down Enter`）、`scroll`、`scroll_to`、`wait` |
| `chrome_form_input` | 按 ref 设置表单项的值：文本、复选框、下拉框的选项 |
| `chrome_javascript` | 在页面中运行 JavaScript 并取回结果；顶层 `await` 可用，脚本最后得到的 Promise 也会等待，被拒绝时作为错误返回 |
| `chrome_console` | 页面打印的日志和未捕获的异常 |

- **只限 “harness” 标签组。** 工具只能操作名为 `harness` 的标签组里的标签页，别的碰不到：`chrome_navigate` 打开第一个标签页时会建立这个组；你可以把一个标签页拖进去交给模型，也可以拖出来收回。只打开 `http` 和 `https` 页面；浏览器自身的页面（`chrome://…`）和应用商店对扩展是关闭的。
- **连接方式。** 扩展向 Chrome 请求名为 `com.harness_agent.chrome` 的 native messaging host，Chrome 便为它启动 `harness` 二进制。这个 host 在 `~/.harness/chrome/run/` 下监听一个 Unix socket，把各个 harness 进程的请求转给扩展，再把回答送回，所以多个会话、多个 `harness` 进程共用一个浏览器。进程必须先出示 host 写在 socket 旁边的 token（两者都只有你能读），而[沙箱](#沙箱)对模型的命令隐藏这个目录：命令只能通过这些工具（及其权限检查）碰到浏览器。
- **什么会挂上调试器。** 读取页面和填写表单在扩展的隔离环境（isolated world）里运行，不需要调试器。鼠标和键盘事件（真实事件，`isTrusted` 为真，正是网站期望的）、截图、`chrome_javascript` 和 `chrome_console` 通过 `chrome.debugger` 进行，第一次需要时挂到该标签页上，闲置一分钟后放开。挂上时会打开焦点模拟，让后台标签页像在前台一样接收输入、绘制画面：模型在它的标签页里干活，你留在你自己的标签页。挂着的时候 Chrome 会显示“harness 已开始调试此浏览器”的提示条；点其中的“取消”会断开，下一次需要调试器的调用会被拒绝一次，并告诉模型是你叫停的。`Runtime` 域（页面脚本曾能察觉它的副作用）只在 `chrome_console` 读取日志的那一刻打开。页面的 DOM 和它自己的脚本里不会被加进任何东西，扩展也不向页面暴露任何文件，所以网站无从探测它。
- **这是你的浏览器，不是隐身的浏览器。** 去掉的是“自动化浏览器”的那些标记。按行为打分（点击有多快、多规律）的网站仍可能弹出验证；模型在那里做的任何事都是以你的身份做的：系统提示词要求它在替你做无法撤销的事情之前先问。
- **[权限](#权限)。** `chrome_tabs`、`chrome_read_page`、`chrome_screenshot` 和 `chrome_console` 只是查看，所以不询问就运行，只读子代理也能用；其余的会改动东西：`default` 模式下会询问，plan 模式下被拒绝。`chrome_navigate` 与 `web_fetch` 一样会访问网络，所以 plan 模式下也是询问，规则按域名写：`chrome_navigate(domain:docs.rs)`、`chrome_navigate(domain:*.github.com)`（在本会话中允许时，建议的规则是该网页的域名）。其他工具的规则直接写工具名（`chrome_computer`）。开启沙箱且 `network` 关闭时，这些工具拒绝运行，与 `web_fetch` 一样。
- 同一个标签页上的调用按顺序执行；不同标签页可以并行。`type` 会一次性插入普通文本；网页需要逐个按键事件时用 `key`。
- 截图会缩到长边不超过 1568 像素、约 115 万像素（JPEG），也就是模型不必再缩放就能看到的大小；模型给出的坐标会换算回去。窗口没在显示的标签页就在原地截图：焦点模拟让它保持绘制，停止绘制的页面用一个很小的 screencast 推一把；只有这样仍不行时才把它切到前面截图，截完再切回你原来的标签页。
- 超过 50,000 字节的页面与[大输出](#大输出)一样，只返回开头和结尾，全文放在文件里，模型可以用 `grep` 在其中找元素。
- 调试器挂着时，页面弹出的对话框（`alert`、`confirm`、`prompt`、离开有未保存修改的页面）会被自动确认，下一个结果会说明；否则它留在标签页里等你处理，调用会超时并提示可能有对话框开着。
- 尚未支持：读取其他站点的 iframe（同站 iframe 和开放的 shadow tree 可以读）、上传文件、网络请求记录（通过 `chrome_javascript` 执行 `performance.getEntriesByType("resource")` 可以拿到大部分）、录屏，以及 Windows。

## Code mode

除非配置中写了 `"code_mode": false`，模型还有一个 `code` 工具：它写一段 JavaScript，把其他工具当作 async 函数调用，一连串或一大批调用只要一个来回，并且回到模型的只有脚本打印的内容和最后一个表达式的值，而不是每个工具的结果。

```js
const files = await tools.grep({pattern: "oldName", path: "src"});
await Promise.all(files.map(path => tools.edit({path, old_string: "oldName", new_string: "newName", replace_all: true})));
({files, check: $`cargo check`.nothrow()})
```

**模型能看到哪些工具。** 命令（`bash`、`bash_output`、`kill_shell`）、文件改动（`edit`、`write`）以及向用户提问、加载技能的工具，既可以直接调用，也可以在脚本里调用。[子代理](#子代理subagents)的工具和 `wait_tasks` 只能直接调用。`read`、`grep`、`glob` 和其余工具只通过 `code` 提供；没有 `bash` 的代理例外，它也能直接使用前三个。脚本失败时工具列表不变：工具定义一变，整个会话的提示缓存就会失效。

**脚本里有什么。**

- `tools.name(input)` 的入参与直接调用相同。`code` 工具的描述会给出每个不能直接调用的工具的 TypeScript 签名和返回类型；`ALL_TOOLS` 列出所有工具的 `{name, signature, description, input_schema}`，用于 MCP 工具太多、描述里放不下的情况。
- ``$`git log -n ${count} -- ${path}` `` 通过 `bash` 运行命令。每个值都会成为一个加好引号的参数（数组则为多个），因此无法改变命令本身。结果是 `{stdout, stderr, exitCode, ok}`，退出码非零时抛错，加上 `.nothrow()` 则不抛；还支持 `.text()`、`.lines()`、`.json()` 和 `.timeout(ms)`。被拒绝或超时的调用总会抛错。
- `search(pattern, path, context, limit)`、`view(path, offset, limit)`、`views([...])` 和 `glob(pattern, path, limit)` 是查询的简写。`views` 返回数组，读不了的文件在对应位置给出错误。
- `glob` 给出路径数组；`grep` 给出路径数组、匹配数对象（`count`）或匹配行文本（`content`）；`tools.bash` 给出输出，没有输出时为 `""`；MCP 工具有结构化内容时给出该内容。列表被截断时（默认 1,000 条路径、500 行），无论脚本打印什么，模型都会得到提示。如果 hook 改动了输出，脚本拿到的是 hook 给出的文本。
- `print` / `console.log` 向结果追加内容，最后一个表达式的值放在最后，其中的 promise 会等它完成。多行文本按原样显示，不会变成转义后的 JSON。
- `setTimeout`、`clearTimeout` 和 `sleep(ms)`。没有 Node 或浏览器 API、文件系统和网络。

**如何运行。**

- 脚本在 harness 内置的 QuickJS 解释器中运行，每个会话（以及每个子代理）一个持久的上下文，跑在单独的线程上，内存上限 256 MB。顶层的变量和函数会留给下一次脚本：`let` 和 `const` 会变成 `var`，所以可以再次声明同名变量。使用 `return` 或重复声明 `class` 的脚本在自己的作用域里运行，不会留下任何东西。`/clear` 和 `/resume` 会换一个新的上下文。脚本按调用顺序逐个运行。
- 脚本发出的每个调用都和模型直接调用一样执行：规整入参、PreToolUse hook、[权限](#权限)（ask 规则照样询问）、工作区和文件锁、`/rewind` 检查点、PostToolUse hook。REPL 和桌面端会像显示直接调用那样逐个显示它们；模型给出的 `description` 作为 `code` 调用的标签，`code` 调用本身不需要权限。hook 要求停止回合时，脚本先停，随后回合也停止。这些调用不进入会话历史，所以恢复的会话里只显示 `code` 调用。
- 子代理的 `code` 只能调用该子代理拥有的工具；只读子代理只在它是只读工具时才会拿到它。
- 脚本失败时会说明哪些改动已经成功，避免重复执行。语法错误会显示出错的那一行。
- 工具输出完整地交给脚本（最多 8 MB），不像给模型的[大输出](#大输出)那样截断。脚本自己的结果超过 36,000 字节时缩短。嵌套读取发现的目录指令会随筛选后的结果一起返回。调用返回的图片和 PDF 会随结果一起交给模型，最多 8 张图片和 4 个 PDF，超出的数量会在结果中注明。
- `timeout_ms`（默认 120000，最大 600000）限制脚本自身的执行时间和定时器，不计算等待工具调用的时间。脚本结束时，它发起但尚未完成的调用不会被取消，结果随脚本输出一起返回。

## 上下文压缩

压缩分成生成摘要和继续对话两次请求。生成摘要时，harness 沿用上次成功请求的系统提示、工具定义、顺序和推理强度，保留会话标识和待总结的历史，只在末尾追加一条总结指令。之后保存新记忆、重新加载工具或设置、浏览器专用回合结束、桌面端释放已完成任务的消息，都不影响这份前缀。手动 `/compact [重点]`、自动压缩和 `/btw` 共用这套逻辑。切换模型后会重新计算。模型没有写出可用的摘要（例如调用了工具或超出输出上限）时，会在同一前缀上重试一次。上次压缩后没有新内容时，`/compact` 不发送请求。重启后的会话没有内存中的请求快照，会按当前工具和权限构建请求。缓存命中还取决于网关路由和缓存有效期。

当输入预计达到 `context_window` 减去 `max_tokens` 和窗口 5% 余量时，harness 自动压缩。阈值至少为窗口的一半。默认预留 64k 输出时，256k 和 1M 窗口的阈值分别约为 179k 和 886k。工具仍实际运行。`read`、`grep`、`glob`、`code` 和 `bash` 新返回的成功纯文本至少有 2 KiB、且与前 32 条消息中的结果或带行号片段相同时，可以引用之前的结果。接近阈值时不会提前改写旧输出。

DeepSeek 在至少 12 条消息后还会考虑提前压缩。上一轮主请求实际输入达到 16 万 Token 才会触发，缓存命中率至少 80% 时推迟到 24 万。提前压缩失败或被 hook 阻止后，本回合不再提前尝试。手动压缩、窗口上限和超窗恢复优先。

如果网关先报告上下文超长，harness 会尝试自动压缩已有历史并重发一次。只有摘要请求也被明确拒绝为超长时，才在重试副本上从末尾开始缩短大段成功输出，尽量保留已缓存的前缀，必要时按完整对话或工具调用和结果对移除最早的内容，最多重试四次。生成摘要失败或被中断时，原历史保持不变。达到阈值时首次摘要失败，本回合会带着完整历史继续，再次失败才报错。长回合可以多次压缩，只有连续三次压缩后不到 8 条消息又填满时才停止。系统提示、工具和新消息本身已放不下时，不生成摘要，直接报错。

新的模型上下文包含摘要、工具次数、加载过的技能名、待办清单，以及用户原话（最多约 2 万 Token）、最近读过的文件（每个最多 20,000 字节，总量约为窗口的 10%，DeepSeek 最多约 1.6 万 Token）和最后六条消息中可见回复与纯文本工具结果的摘录（最多约 3,000 Token）。后三项共用一份预算，不超过剩余空间的一半，通常也不超过原历史的一半，短会话压缩后不会因附带文件而变大。过长的单条消息保留首尾。摘录只作引用，隐藏推理和附件不在其中。回合中途压缩时，还会保留当前提问的图片（最多 4 张），重新告知计划模式，并让模型接着做。没有重新附上的文件也保留读取记录，子目录的 `AGENTS.md` 会随下次读取再次提供。尚未回答的新问题原样放在摘要之后。恢复会话时可以回看完整历史，模型只接收最后一次压缩以来的内容。

压缩完成后，桌面端和终端会显示压缩前后大小、摘要耗时及服务返回的用量。命中率按缓存读取量除以包含缓存的输入总量计算。轨迹会区分「生成压缩摘要」和「压缩后首轮」。替换历史后的第一条短请求可能需要为变化的内容重建缓存。`stream-json` 的 `usage` 和最终总量包含摘要请求，`compact` 事件中的 `usage` 是这次压缩的明细，不能重复相加。

## 恢复会话

REPL 和一次性模式的每个会话都会在每一批工具调用之后以及每轮结束时保存到 `~/.harness/sessions/<id>.jsonl`（仅所有者可读），进程崩溃最多丢失正在进行的那一批；轮中途保存的会话可以照常恢复。文件格式：第一行是头部（id、工作目录、第一条提示、模型和时间），之后每行一条消息。`/clear` 会开始一个新文件，旧文件保留。

| | |
|---|---|
| `harness -c` / `--continue` | 继续当前目录最近的会话 |
| `harness -r` / `--resume` | 列出当前目录的会话并选择一个 |
| `harness -r <id>` / `--resume=<id>` | 继续指定会话；id 的唯一前缀即可 |
| `/resume`、`/resume <id>` | 在 REPL 内做同样的事 |

它们可以与一次性模式组合：`harness -c "now run the tests"` 或 `harness -r <id> "..."`（一次性模式下 `--resume` 需要给出 id）。恢复的会话沿用原来的 id；若上次使用的模型仍在配置中，则切换回该模型；在 REPL 中会重新显示最后几轮。推理块会被保留，因此仍会发回给产生它的模型。恢复时会清空已读记录，精确的局部编辑仍可直接匹配。桌面任务也以同样方式保存：新建任务时，桌面端会列出这个目录下保存的会话，可以在新任务中（主代理上）继续其中一个，并显示它之前的内容；已经在某个任务中打开的会话会直接打开那个任务。

复制会话的方式：CLI 里输入 `/fork [id]`（不带 id 复制当前会话，带 id 复制已保存会话）会创建一个新会话并打印它的 id，当前会话不变；桌面端的每个已保存会话行和会话菜单里有 **分叉会话**（整段复制），每轮结束后的最终回复下有 **从此回复后分叉**（保留到这条回复为止，包含该回复），输入框也可以输入 `/fork` 复制整段会话；这些操作会直接打开一个新的空闲任务。主代理还可以用 `fork_session` 工具复制会话：不传 `session_id` 时复制当前会话，只包含这一轮开始之前已完成的对话；传入已保存会话的 id 或唯一前缀则复制那个会话（沿用它的工作目录；桌面端的按钮则在当前工作目录复制）。新会话有自己的 id、标题后加 `(fork)`，沿用原消息和模型，不开始新一轮，也不改动原会话，可以照常用 `/resume <id>` 继续，也会出现在桌面端的历史会话列表里。它不复制文件的回退检查点；正在运行的任务要先等它空闲才能通过按钮 Fork。

## 回退

与 Claude Code 一样，你在 REPL 中发送的每条提示都是一个检查点：在它之后 `edit` 或 `write` 第一次修改某个文件之前，该文件原来的内容会被保留（若文件尚不存在，则记下这一点）。`/rewind`，或在空的提示符下按两次 Esc，会列出会话中的提示（最近的在前），以及每条提示改动了几个文件。按编号选择一条，查看回到它之前会改动哪些文件（`+3 -1`、`removed`、`recreated`），然后选择恢复什么：

| | |
|---|---|
| 代码和对话 | 以下两项都做 |
| 对话 | 这条提示及其之后的内容从对话中移除，提示放回输入框，可以修改后重新发送；文件保持现状 |
| 代码 | 之后改动过的每个文件都恢复到这条提示之前的样子，之后新建的文件被删除；对话保持不变 |

- 只跟踪 `edit` 和 `write`（包括子代理的）做的修改。`bash` 命令、MCP 工具或你的编辑器所做的修改不会被跟踪，恢复代码时会覆盖你之后对这些文件做的修改：它不能替代版本控制。
- 一轮运行期间从输入框发送的消息属于这一轮的提示；为后台子代理的报告运行的一轮不产生检查点。
- 上下文压缩会连同之前的对话一起移除更早的检查点：只能回退到压缩之后的提示。
- 回退对话会清空已读记录，批量修改和整文件覆盖需要重新读取。
- 检查点随会话一起保存，保留的文件版本在 `~/.harness/file-history/<id>/`（仅所有者可读），因此 `--continue` 或 `/resume` 之后仍然可用。回退到第一条提示的会话不再保存。在桌面端，任务 `⋯` 菜单里的 `回退…` 会列出它的提示，可以回到其中一个之前，恢复代码、会话或两者；该提示会回到消息输入框中。

## 权限

默认情况下 harness 和以前一样，运行每个工具调用都不询问；约束模型命令的是操作系统[沙箱](#沙箱)。[配置](#配置)中的 `permissions` 部分（Claude Code 的格式）可以让它先询问，或者直接拒绝：

```json
{
  "permissions": {
    "defaultMode": "default",
    "allow": ["Bash(cargo test:*)", "Bash(git status)", "mcp__exa"],
    "ask": ["Bash(git push:*)"],
    "deny": ["Read(.env)", "Bash(rm -rf:*)", "mcp__gh__delete*"]
  }
}
```

- 规则使用 Claude Code 的权限语法，与 hook 的 `if` 相同：用工具名或 Claude Code 的叫法（`Bash`、`Edit`、`read`），括号里写命令的开头（`git commit:*`）或路径要匹配的模式（`src/**`，匹配原样的路径，或相对于工作目录、worktree 子代理的 worktree 的路径；`.` 和 `目录/..` 会先去掉，所以 `Read(.env)` 也管 `./.env`）。`mcp__<服务器>` 表示该服务器的所有工具，末尾的 `*` 表示名字以此开头的工具。
- 复合命令（在引号外按 `&&`、`||`、`;`、`|`、`|&`、`&` 和换行拆分；`2>&1` 这类重定向不拆）只要有一段命中 deny 或 ask 规则就拒绝或询问；只有每一段都被允许（可以是不同的规则）时才直接放行：`Bash(cargo test:*)` 放行 `cargo test 2>&1`，但不放行 `cargo test && make`。带命令替换（`$(…)`、反引号、`<(…)`）、heredoc、`#` 注释或 `$'…'` 引号的命令，任何 `Bash(…)` 模式都不会放行；只写 `Bash` 则放行所有命令。
- 和 Claude Code 一样，规则对每段命令既按原样匹配，也去掉包装命令后匹配：`timeout`、`time`、`nice`、`nohup`、`stdbuf`、`command`、`builtin`、`noglob` 以及不带选项的 `xargs`，所以 `Bash(npm test:*)` 放行 `timeout 30 npm test` 和 `nice -n 5 npm test`。allow 规则还会越过开头对只影响输出或日志的变量的赋值（`NODE_ENV`、`CI`、`RUST_LOG`、`NO_COLOR`、`LANG` 等），其他变量不行（`PATH=. npm test` 会询问）；deny 和 ask 规则越过任何赋值，所以 `Bash(rm:*)` 会拒绝 `FOO=1 nohup rm -rf x`。`npx`、`watch`、`docker exec` 这类运行器不会被去掉。
- 和 Claude Code 内置的那组命令一样，只读的命令无需规则即可运行，在任何模式下都如此，除非 deny 或 ask 规则另有规定：`ls`、`cat`、`head`、`tail`、`grep`、`wc`、`diff`、`stat`、`du`、`echo`、`pwd`、`cut`、`tr`、`basename`、`dirname`、`realpath`、`which`（`-a`、`-s`）、不带 `-exec`、`-delete`、`-fprint` 等动作的 `find`、进入工作目录下某个目录的 `cd`，以及只读形式的 `git`（`status`、`diff`、`log`、`show`、`blame`、`ls-files`、`rev-parse` 等；不含 `grep`，它的 `-O` 会运行程序；`branch`、`tag`、`remote`、`stash` 只限列出；子命令前除 `--no-pager` 外不能有选项，不能带 `--output` 或 `--ext-diff`）。这份清单是 harness 自己定的：Claude Code 没有公布它的完整清单。这类命令在以下情况仍会询问：重定向到文件或从文件读入（只允许 `/dev/null` 和 `2>&1` 这类重定向）、展开了什么（`$VAR`、`~`）、用路径或引号写命令名（`/bin/ls`）、指名了 `Read` deny 规则覆盖的文件（存在这类规则时，`cd` 之后的任何相对路径都算），或在存在这类规则时带有未加引号的通配符（`find` 和 `git` 一律不接受通配符）；同一条命令里 `cd` 到别处之后的 `git` 也会询问，因为它可能运行另一个仓库的 hooks。所以 `cargo test && git status` 只需要 `Bash(cargo test:*)`。
- 和 Claude Code 一样，规则放行的是命令本身，而不是它重定向写入或读取的文件（`> file`、`>> file`、`2> file`、`&> file`、`< file`），也不是它用 `tee` 写的文件：只有每个这样的文件都在工作目录内、或被 `Edit`（`<` 则是 `Read`）的 allow 规则覆盖，并且写法明确（没有 `$VAR`、`~` 或通配符）时，规则才会让命令直接运行。`Bash(cargo test:*)` 直接运行 `cargo test > out.log`，但 `cargo test > /tmp/out` 会询问；`/dev/null` 和 `2>&1` 总是没问题。命令以这种方式写入 `Edit` deny 规则覆盖的文件、或读取 `Read` deny 规则覆盖的文件时，在任何模式下都会被拒绝：拒绝 `Edit(.env)` 后，`echo x > .env` 会被拒绝。
- deny 规则在任何模式下都拒绝调用，即使 PreToolUse hook 给了 `allow`。其次，ask 规则在任何模式下都会询问，即使 hook 给了 `allow`（与 Claude Code 一致）。然后，hook 的 `ask` 会询问，它的 `allow` 会放行（plan 模式下只放行只读的调用，对会改动东西的调用不起作用）。再次，allow 规则或你在本会话中允许过的规则会直接放行。都不匹配时由模式决定：

| 模式 | |
|---|---|
| `bypassPermissions`（默认） | 全部运行 |
| `default` | 只读的调用直接运行（`read`、`grep`、`glob`、`lsp`、标记为只读的 MCP 工具，以及上面那些只读的命令），开启沙箱时 `bash` 也直接运行（在 `sandbox` 部分设置 `"auto_allow_bash": false` 则它也要询问）；其余都要询问 |
| `acceptEdits` | 同 `default`，另外工作目录中文件的 `edit` 和 `write` 直接运行 |
| `plan` | 只运行只读的调用（包括只读的命令），其余都拒绝，并告诉模型先调研、再给出计划；离开 plan 模式时会告诉它可以动手了 |

- 启动或等待其他工作的工具（`agent`、`message_agent`、`stop_agent`、`wait_tasks`、`bash_output`、`kill_shell`）从不询问；它们启动的子代理的调用会询问，因为子代理共享所在会话的权限和模式。后台子代理的询问和主代理的一样显示。
- 在 REPL 中，询问会占据输入框的位置：显示 `Allow bash(make)?` 和需要询问的原因（编辑还会显示改动的行；标题只显示了命令或 `code` 脚本的一部分时会显示全文，其他工具（如 MCP 工具）的输入除非标题已完整显示，否则逐字段列出，最多 12 行，其余可在询问时按 Ctrl+O 查看），按 1 允许，按 2 允许并在本会话中放行同类调用（如 `Bash(make:*)`、`Edit`；复合命令会为每段尚未放行的命令各加一条规则，最多五条；规则无法覆盖整条命令时不提供这一项），按最后一项或 Esc 拒绝并让模型换个做法。在桌面端，询问显示在任务里，带有按钮和完整命令或输入。会先运行 `PermissionRequest` [hook](#hooks)，它可以代你决定。无法询问时（一次性模式、重定向的输入、fork 运行的技能），调用会被拒绝，并告诉模型怎样才能被允许。
- 用 Shift+Tab、`/permissions` 或 `--permission-mode 模式` 切换模式；当前模式不是启动时的模式时，会显示在输入框下方。桌面端在 `⋯` 菜单中按任务设置。

## 沙箱

`harness --sandbox`（或 `HARNESS_SANDBOX=1`，或在配置的 `sandbox` 部分写 `"enabled": true`）让模型的 `bash` 命令和 `grep` / `glob` 搜索在操作系统沙箱里运行：macOS 用系统自带的 Seatbelt（`sandbox-exec`），Linux 用 [bubblewrap](https://github.com/containers/bubblewrap)（`apt install bubblewrap` / `dnf install bubblewrap`；它需要非特权用户命名空间，有些容器里没有）。`--no-sandbox` 或 `HARNESS_SANDBOX=0` 可以单次关闭。沙箱无法启动时，harness 直接退出，不会在没有沙箱的情况下运行。

- **读**：除 `deny_read`、`~/.harness/chrome/run`（[Chrome](#chrome) 工具连接浏览器所用的 socket）和 `~/.harness/worktree-owners`（worktree 的所有权记录）以外都可读。
- **写**：只能写工作目录、临时目录（`/tmp`、`/var/tmp`、`$TMPDIR`，macOS 上还有每用户的临时和缓存目录）、`allow_write`，以及 worktree 根目录（默认 `~/.harness/worktrees`，主代理用来管理 worktree）。在一个 worktree 中运行的子代理规则更窄：它可以写自己的 worktree 和提交所需的共享 git 元数据（主检出的 index/HEAD、config 和 hooks 除外），但不能写主检出或其他 worktree。工作目录中的 `.harness/`、`.claude/`、`.mcp.json`，以及 git 仓库中的 `.git/hooks/`、`.git/config`、`.git/config.worktree` 和 `.git/commondir`（它指明 git 读取哪个仓库的配置）保持只读，因为它们会让代码之后在沙箱外运行（MCP 服务器、hooks、`core.fsmonitor`）；每个关联 worktree 的 `.git/worktrees/<id>/` 中的 `commondir` 和 `config.worktree` 同样只读。`.git` 和这些 worktree 目录不能被重命名或删除（因此 `git worktree remove` 要在沙箱外运行）。Linux 上 bwrap 会在尚不存在的受保护路径处挂载占位；缺失的 `.git/commondir` 的占位是内容为 `.` 的文件（git 照旧读取 `.git`；空文件会让 git 无法运行），由 harness 在沙箱命令运行期间创建、结束后删除：这期间 `git rev-parse --git-common-dir` 会输出绝对路径，harness 被杀掉时这个文件会留到它下一次运行沙箱命令。
- **网络**：只允许回环地址（本地服务和测试可用，DNS 和外连会失败），除非设置 `"network": true`。
- 命令在没有终端的新会话中运行。Linux 上还有独立的 PID 命名空间，后台任务随命令一起结束；macOS 上无法运行 setuid 程序（`sudo`、`ps`）。

`read`、`edit`、`write` 和 `lsp` 工具按同样的规则检查。`/sandbox` 显示这些规则，REPL 横幅会显示 `sandboxed`，系统提示词也会告诉模型这些限制，让它报告被拦截的操作，而不是设法绕过。MCP 与语言服务器、[hooks](#hooks) 和 harness 本身不在沙箱中。

```json
{
  "sandbox": {
    "enabled": true,
    "network": false,
    "allow_write": ["~/.cargo/registry", "~/.npm"],
    "deny_read": ["~/.ssh", "~/.aws", ".env"]
  }
}
```

路径支持 `~/` 和 `${VAR}`，相对路径相对于工作目录。规则重叠时更深的路径优先，所以 `"deny_read": ["~"]` 会隐藏主目录，但其中的工作目录仍可正常使用。配置只来自你自己的配置文件，仓库无法关闭沙箱。git 元数据不在工作目录内时（没有使用 worktree、而工作目录是仓库的子目录），需要把它的路径加入 `allow_write` 才能提交；worktree 会话的共享元数据会自动允许。Linux 上，尚不存在的受保护路径在命令运行期间由一个空的占位替身覆盖，没有命令运行后即删除。

## MCP 服务器

在[配置](#配置)的 `mcpServers` 下声明服务器，结构与 Claude Code 的 `.mcp.json` 相同。项目的 `.mcp.json` 不会被读取；需要的服务器请复制到你的配置里。

```json
{
  "mcpServers": {
    "fs": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
    "remote": {
      "type": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer ${API_TOKEN}" }
    }
  }
}
```

- 传输方式：`stdio`（设置了 `command` 时的默认值）和可流式的 `http`（设置了 `url` 时的默认值），通过官方 Rust SDK [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk) 实现。stdio 服务器可以用 `cwd` 指定运行目录。
- 远程 OAuth 登录请运行 `harness mcp login NAME` 并打开输出的网址。PKCE 回调监听本机回环地址，凭据保存在 `~/.harness/oauth/` 下并自动刷新。用 `harness mcp status NAME` 检查，或用 `harness mcp logout NAME` 清除本地登录。插件服务器名为 `plugin:插件名:服务器名`。
- 服务器配置支持 `oauth`、`oauth_resource`、`scopes`、`headersHelper`、`enabled_tools`、`disabled_tools` 和按工具审批。缺失的环境变量会被报告。权限规则和钩子可使用缩短前的完整工具名。
- 每个字符串中的 `${VAR}` / `${VAR:-default}` 都会从环境变量展开。
- 服务器在启动时于后台并发连接：REPL 立即可用（启动信息会显示还有几个服务器在连接），第一次请求前才等待它们连完，这样一个对话从一开始就有相同的工具，prompt cache 的前缀也保持不变。one-shot 模式和桌面端会先等连接完成再开始。连接失败的服务器会被报告并跳过；`/mcp` 会显示每个服务器连接用了多久。
- 连接断开时（服务器退出，或 HTTP 会话过期），下一次调用会重新建立连接，工具列表沿用最初获取的那份。被断线打断的调用只有在工具标记为只读（`readOnlyHint`）时才会自动重试；否则会告诉模型这次调用可能已经生效。重连失败后的 10 秒内，调用会直接失败，之后才会再次尝试重连。
- `/reload-plugins` 会保留配置没有变化的插件 MCP 服务器继续运行，不会重新启动它们。
- 工具以 `mcp__<server>__<tool>` 形式暴露。超过 API 64 个字符上限的名字会从服务器名的末尾截短，并以整个名字的哈希结尾，同一服务器的工具因此不会重名。文本、内嵌文本资源和 PNG/JPEG/GIF/WebP 图片会传回给模型。
- stdio 服务器的 stderr 写入 `$TMPDIR/harness-mcp-<server>.log`。
- `"alwaysLoad": true` 让一个服务器的工具始终完整加载，即使其他工具被[延迟加载](#延迟加载的工具)。

### 延迟加载的工具

MCP 工具一多，还没开始干活就会占掉大量上下文。当它们的定义会占上下文窗口十分之一以上、且 provider 开启了 `tool_search` 时，对话会像 Claude Code 一样延迟加载它们：这些工具带 `defer_loading` 发送，API 不把它们的描述和 schema 放进上下文，模型只在一条 `<deferred-tools>` 消息里看到它们的名字。需要哪个，模型就用 `tool_search` 工具（hook 里叫 `ToolSearch`）加载：按名字（`select:mcp__gh__create_issue,mcp__gh__list_issues`）、按前缀（`mcp__gh`）或按关键词（`github issue`；`+slack send` 要求名字里有 `slack`）。搜索在本地进行，结果是 `tool_reference` 块，API 会把它们替换成完整定义；工具列表始终不变，prompt cache 的前缀也就不变。

- 对话在第一次请求前决定一次，直到 `/clear` 都保持不变；恢复或 fork 出来的对话，如果原来延迟了工具，会继续这样做。子代理按自己的工具单独决定。
- 延迟的工具有变化时、以及 compact 之后，会再告诉模型一次，并列出它之前加载过、需要重新加载的工具。
- 不使用 `defer_loading` 时（OpenAI provider，或 provider 拒绝了它之后），所有工具都完整发送，`tool_search` 加载了什么以文本告诉模型，所以 `/model` 切换后对话照常继续。

## Hooks

Hooks 在 agent 循环的特定时机运行你自己的命令：拦截危险命令、编辑后格式化文件、给 prompt 补充上下文，或者在测试通过前让模型继续干活。格式沿用 [Claude Code 的 hooks](https://code.claude.com/docs/en/hooks)（Codex 也是同一套），为它们写的脚本在这里也能用。在[配置](#配置)的 `hooks` 下声明：

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "~/.harness/hooks/guard.sh" }] }
    ],
    "PostToolUse": [
      { "matcher": "Edit|Write", "hooks": [{ "type": "command", "command": "~/.harness/hooks/format.sh", "timeout": 30 }] }
    ],
    "Stop": [
      { "hooks": [{ "type": "prompt", "prompt": "Did the agent run the tests after its last change? $ARGUMENTS" }] }
    ],
    "Notification": [
      { "hooks": [{ "type": "command", "command": "terminal-notifier", "args": ["-message", "harness is waiting"] }] }
    ]
  }
}
```

| 事件 | 运行时机 | matcher 匹配 | 能做什么 |
|---|---|---|---|
| `PreToolUse` | 工具调用之前 | 工具名 | 拦截调用（退出码 2，或 `permissionDecision: "deny"`）、修改输入（`updatedInput`）、补充上下文 |
| `PostToolUse` | 调用成功之后 | 工具名 | 给模型反馈（退出码 2，或 `decision: "block"` 加 `reason`）、补充上下文、替换结果（`updatedToolOutput`） |
| `PostToolUseFailure` | 调用失败之后 | 工具名 | 给模型反馈、补充上下文 |
| `UserPromptSubmit` | 你的 prompt 发出之前；`/命令` 按你输入的原样给出，尚未展开 | — | 拒绝它（退出码 2 或 `decision: "block"`；原因显示给你）、补充上下文 |
| `Stop` | 模型结束回合时 | — | 让它继续干活（退出码 2 或 `decision: "block"`；原因就是给它的指示） |
| `SubagentStart` | 子代理的第一个请求之前 | agent 类型 | 给子代理补充上下文 |
| `SubagentStop` | 子代理结束一次运行时 | agent 类型 | 与 `Stop` 相同，作用于子代理 |
| `PreCompact` | 会话[压缩](#上下文压缩)之前 | `manual`（`/compact`）、`auto` | 阻止压缩（退出码 2 或 `decision: "block"`）；自动压缩被阻止时跳过压缩、请求照常发出，可能超出上下文窗口 |
| `PostCompact` | 压缩之后 | `manual`、`auto` | 不影响执行；会收到摘要 |
| `SessionStart` | 会话的第一个请求之前，以及 `/clear`、`/resume` 或压缩之后 | `startup`、`clear`、`resume`、`compact` | 补充上下文 |
| `SessionEnd` | 发过请求的会话结束时：`/clear` 或 `/resume` 替换它之前、退出 REPL 时、one-shot 运行结束时、删除其桌面任务时 | `clear`、`resume`、`prompt_input_exit`、`other` | 不影响执行；默认只有 1.5 秒，可用 `timeout` 设置（最多 60 秒） |
| `Notification` | 一个回合结束后，REPL 提示符或桌面任务等你输入已满 60 秒时 | `idle_prompt` | 不影响执行；会收到 `notification_type` 和 `message`，可用来弹出桌面通知 |
| `PermissionRequest` | 就某个工具调用询问你之前（见[权限](#权限)） | 工具名 | 代你决定：`hookSpecificOutput.decision.behavior` 为 `"allow"` 或 `"deny"`（可带给模型的 `message`）；它还会收到 `permission_suggestions` |

- hook 以 `sh -c <command>` 在工作目录中运行（worktree 子代理的是它的 worktree，输入中的 `cwd` 也是它），不在沙箱内，`$CLAUDE_PROJECT_DIR` 和 `$HARNESS_PROJECT_DIR` 都设为 harness 启动时所在的目录。给出 `args`（字符串列表）时，`command` 带着这些参数直接启动、不经过 shell，参数不会被展开或切分（插件 hook 中的 `${CLAUDE_PLUGIN_ROOT}` 等仍会替换）。事件以 JSON 从 stdin 传入：`session_id`、`transcript_path`（保存的会话文件）、`cwd`、`hook_event_name`、`model`、`permission_mode`（会话的[权限模式](#权限)）、子代理中的 `agent_id` 和 `agent_type`，以及事件自己的字段（`tool_name`、`tool_use_id`、`tool_input`、`tool_response` 或 `error`；`prompt`；`stop_hook_active`、`last_assistant_message`；`trigger`、`custom_instructions`、`compact_summary`；`source`、`reason`）。
- 退出码 0：stdout 以 `{` 开头时按 JSON 读取（`continue` / `stopReason`、`systemMessage`、`decision` / `reason`、`hookSpecificOutput`），否则对 `SessionStart`、`SubagentStart` 和 `UserPromptSubmit` 作为给模型的上下文，对其他事件忽略。退出码 2 表示拦截，stderr 是原因。其他退出码、超时（`timeout`，单位秒，默认 600）、命令无法启动或无效 JSON 会显示给你，不影响执行；除非 command hook 设置了 `"onFailure": "block"`：这时失败与退出码 2 一样会拦截，适合出错时也不能被绕过的守卫脚本。`continue: false` 结束当前回合。
- 工具也可以用 Claude Code 的名字匹配，hook 看到的也是这些名字：`bash` 是 `Bash`，`read` / `edit` / `write` / `grep` / `glob` / `lsp` 是 `Read` / `Edit` / `Write` / `Grep` / `Glob` / `LSP`，`web_fetch` 是 `WebFetch`，`deepseek_search` 是 `WebSearch`，`agent` 是 `Agent`（或 `Task`）；MCP 工具仍是 `mcp__<server>__<tool>`。只由名字组成的 matcher（`Edit|Write`）做精确匹配，其他的按正则表达式匹配（`mcp__fs__.*`），空串或 `*` 匹配全部。文件工具的 `path` 也会以 `file_path` 给出，`updatedInput` 用哪个都可以。
- `permissionDecision: "ask"` 会让这次调用先询问用户（见[权限](#权限)），`"allow"` 则不询问直接运行，除非被 deny 规则拒绝或 ask 规则要求询问；plan 模式下它对会改动东西的调用不起作用。
- `prompt` 类型的 hook（`{"type": "prompt", "prompt": "…", "model": "…", "timeout": 30}`）不运行命令，而是询问模型：当前会话的模型，或者 `model` 指定的、provider 认识的模型（Claude Code 的 `haiku` 之类别名不算）。事件的输入 JSON 替换 prompt 中的 `$ARGUMENTS`（没有占位符时附在末尾），模型回答 `{"ok": true}` 或 `{"ok": false, "reason": "…"}`；`ok: false` 等同于退出码 2 加上该原因，所以 Stop 上的 prompt hook 能让模型继续干活。默认 30 秒，可用 `timeout` 设置；它的请求不计入 `/usage`。
- 匹配同一事件的所有 hook 同时运行，最多同时 12 个；同一条命令列出两次只运行一次。hooks 在子代理（用 `SubagentStop` 代替 `Stop`）和桌面任务中同样生效。
- hook 给模型的内容放在 `<hook-feedback>` 块中；给你的内容（`systemMessage`、拒绝原因、运行失败）显示为 `⚑` 开头的一行。
- `if` 用 Claude Code 的权限规则语法把工具事件的 hook 限定到部分调用：`Bash(git commit:*)` 或 `Bash(git push *)`（命令，或复合命令中的某一段，以此开头，去掉权限规则会越过的包装命令和赋值后也算；`*` 匹配任意内容）、`Edit(src/**/*.ts)`（文件路径），或只写工具名。`async: true` 的 hook 在后台运行，不阻塞调用；它给模型的内容随下一个请求发出。`asyncRewake: true` 同样在后台运行，若以退出码 2 结束，则用 `rewakeMessage` 加上 hook 给出的原因唤醒模型，模型空闲时会单独开一个回合。
- 首次 `UserPromptSubmit` 前会先运行 `SessionStart`。新增事件包括 `UserPromptExpansion`、`PreSkillShellCommand`、`PostToolBatch`、`PermissionDenied`、`StopFailure`、`Interrupt`、`PreModelRequest` 和 `PostModelRequest`。模型请求按每次尝试记录。`Skill` 的输入包含 `skill` 和 `args`。
- 另支持 `http`（HTTPS 或本机回环 HTTP）、`mcp_tool` 和 `agent`（限 read、grep、glob 的只读审查）。HTTP 请求头只展开 `allowedEnvVars` 列出的变量。命令钩子支持 `shell`、`once`、`statusMessage` 和 `rewakeSummary`。会话启动命令可向 `$CLAUDE_ENV_FILE` 追加字面量 `export KEY=value`。Cursor 插件可采用扁平的 `hooks-cursor.json` 配置。

## 项目说明

如果工作目录下有 `AGENTS.md`，它的内容会放进系统提示词，主代理和子代理都有（内置的 `explore` 只做搜索，不带）。超过 40,000 字节时在行尾截断，并告诉模型其余部分自己读取。另外还会读取两种：

- `~/.harness/AGENTS.md`：你自己给所有项目的说明，也放进系统提示词，在项目的说明之前（20,000 字节处截断）。
- 工作目录的子目录里的 `AGENTS.md`（如 `crates/core/AGENTS.md`）：模型第一次用 `read` 读取它下面的文件时，附在文件内容之后，由外到内，每个只附一次（20,000 字节处截断）。[压缩](#上下文压缩)之后会再附一次，因为模型已经看不到它们了。

不会查找其他文件（`CLAUDE.md`、上级目录中的文件）。

在 git 仓库中，会话的第一条消息（REPL 的第一个会话、`/clear` 之后、每个新的桌面任务；子代理不带）还会像 Claude Code 一样附上仓库的快照：当前分支、主分支（`origin/HEAD`）、`git status --short`（最多 40 行）和最近 5 个提交，并注明这是会话开始时的状态。它放在消息里而不是系统提示词里，因为系统提示词的缓存前缀要与同一项目的其他会话共享。为此运行的 git 不会占用 index 锁，也不运行 fsmonitor 程序；对话记录和已保存会话的列表里不显示它。在配置中设置 `"git_status": false` 可以关闭。

harness 在会话开始、`/clear` 或 `/resume` 后以及新建桌面任务时读取项目说明。`/init` 让模型创建或精简 `AGENTS.md`，建议用不到 40 行短句写下核实过的常用命令和项目特有的约束。模型会参考代码、README 和其他代理的说明（Claude Code、Cursor、Copilot），并保留这些文件不动。用 `/init <说明>` 指定其他要涵盖的内容。一次性模式（`harness /init`）和桌面端同样可用。

## 记忆

需要跨会话保留的内容存成 Markdown 文件，每条事实一个文件，可以随时查看、修改和删除：

- `~/.harness/memory/user/`：关于你和你的工作习惯，用于所有项目
- `~/.harness/memory/<仓库名>-<哈希>/`：关于某个仓库，它的工作树和子目录共用（不在 git 中时按目录区分）

```markdown
---
name: 分叉入口位置
description: 分叉按钮应放在哪里；修改消息操作前先看。
type: feedback
---

从模型回复结束处分叉，不放在用户输入下方：……
```

会话开始时带上名称、说明和正文摘录（全局、仓库各约 4 KB），模型需要时用 `memory_read` 读取全文。列表在本次会话中保持不变，因此保存记忆不会使提示缓存失效。没有 frontmatter 的文件也能用，以第一行作为说明。

当你要求记住某事、纠正它的做法，或说明长期偏好和决定时，模型用 `memory_save` 保存。它被要求不保存代码、git 历史或 `AGENTS.md` 中已有的内容、当前任务的进度和机密，形似密钥或密码的文本会被拒绝。保存无需确认，删除（`memory_delete`）需要确认，两者都会在对话中显示原来的内容，也都遵守 `permissions` 规则。子代理没有记忆工具。

用 `/memory`、桌面设置中的「记忆」或直接在文件中查看和修改。`/memory tidy`（「让 Harness 整理」）让模型找出过时、重复和多余的记忆，先提出方案，同意后才修改。`"memory": false`、`/memory off` 或设置中的开关会对新会话关闭记忆，同时关闭桌面端项目的历史搜索工具。`--bare` 也不带记忆。

### 自动学习

桌面端默认每 30 秒检查一次。启用记忆的新主会话空闲两分钟后，后台会把首条和近期可见对话文本发送给整理模型，提取任务摘要，再合并最近 16 条有效摘要。会跳过疑似密钥的消息，过滤无法保证识别所有敏感信息。整理模型默认使用当前默认模型，可能与原会话的模型不同。可在记忆设置中指定 `memory_model`、调整 `memory_daily_limit`（默认各工作区共用每天 24 次逻辑请求，按 UTC 重置）或关闭 `memory_learning` 暂停学习。关闭总开关也会暂停学习。

摘要保存在 `data.db`，按工作区和项目 ID 隔离。新对话自动带上整合摘要，整合尚未完成时使用近期摘录。用 `memory_recall` 搜索或按会话 ID 读取详情。默认回看 90 天，读取详情会延长保留时间。归档、移动、改写或删除来源会使旧摘要失效。设置中可查看摘要、立即学习最多 3 条会话（包括升级前开放记忆工具的会话）或忘记指定会话。忘记会移除摘要并阻止再次学习该来源，原始对话和已有对话的提示快照仍保留。CLI 只使用手动记忆。

桌面端打开工作区时会一次性导入旧版本的笔记，原始数据保留在 `~/.harness/data.db`。

必须始终遵守的规则应写进 [`AGENTS.md`](#项目说明)，记忆用来保留过程中出现的信息。

## 技能（Skills）

技能是一个包含 `SKILL.md` 的目录（[Agent Skills](https://agentskills.io) 格式）：

```markdown
---
name: release-notes
description: Draft release notes from the git log. Use when asked for a changelog.
---
1. Run `git log --oneline <last-tag>..HEAD` ...
```

技能在 `.harness/skills/`、`.claude/skills/`、`.agents/skills/`（Codex 等 agent 共用的位置）、`~/.harness/skills/`、`~/.claude/skills/` 和 `~/.agents/skills/` 中发现（名称冲突时靠前的优先），[插件](#插件plugins)也可以带来技能。预先提供给模型的只有每个技能的名称和描述（截断到 300 个字符），列在 `skill` 工具里；正文在模型调用该工具或你输入 `/<name>` 时才加载。技能自带的脚本和参考文件通过普通工具使用，路径相对于技能的基准目录（加载的技能会说明该目录）。

与 Claude Code 相同：

- 正文中的 `$ARGUMENTS` 替换为全部参数，`$ARGUMENTS[N]` 或 `$N` 替换为第 N 个参数（从 0 开始，按 shell 的方式切分），`$name` 替换为 frontmatter 的 `arguments` 列表中 `name` 所在位置的参数；`\$` 保留 `$` 本身。没有被占位符用掉的参数以 `ARGUMENTS: …` 附在末尾。`${CLAUDE_SKILL_DIR}` 和 `${CLAUDE_PROJECT_DIR}` 替换为技能目录和工作目录。
- 手动和模型调用技能时，内嵌命令都要经过权限检查。参数按 shell 引用，`PermissionRequest` 和 `PreSkillShellCommand` 可参与处理。
- YAML 支持 `when_to_use`、`paths`、`shell`、`hooks`、`effort`、`allowed-tools` 和 `disallowed-tools`。授权仅在本轮生效，手动调用还可用 `model` 临时切换模型。模板支持 `${CLAUDE_SESSION_ID}`、`${CLAUDE_EFFORT}` 和文件引用。支持嵌套技能目录及 `agents/openai.yaml` 中的 `policy.allow_implicit_invocation: false`。
- `disable-model-invocation: true` 让模型不能加载该技能（只能用 `/<name>` 运行）；`user-invocable: false` 让它不出现在 `/` 命令中。
- `context: fork` 让技能在单独的[子代理](#子代理subagents)中运行：加载它会以技能文本为 prompt 启动一个子代理，只有它的报告会返回（用 `/<name>` 运行时，报告交给模型，由模型接着处理）。`agent` 指定子代理类型（默认 `general-purpose`），`model` 指定其模型（`<provider>/<model>`；`sonnet`、`opus`、`haiku` 和 `inherit` 表示默认模型），`allowed-tools`（`Read, Grep, Bash(git status:*)`；括号内的部分忽略）只保留其代理工具中列出的那些。子代理不能再启动子代理，在子代理中这类技能会就地加载。

Claude Code 的命令（技能的旧形式）同样可用：`.harness/commands/`、`.claude/commands/` 或 `~` 下同名目录（靠前的优先）中的每个 Markdown 文件都以 `/<文件名>` 运行，子目录会多一段（`frontend/component.md` 是 `/frontend:component`）。它们支持相同的 frontmatter（没有 `description` 时用第一行作为说明）和占位符；除非设置 `disable-model-invocation`，模型也能通过 `skill` 工具加载它们。技能与命令重名时技能优先。

## 子代理（Subagents）

用 `harness --agent NAME` 或在桌面端选择代理。定义可设置 `maxTurns`、`background`、`color`、`skills`（预加载说明）及 `memory`（`.harness` 下的 `user`、`project` 或 `local` 范围）。自定义主代理可用 `initialPrompt` 追加初始提示，插件代理忽略该项。未带提供商前缀的 Claude 模型名沿用已配置的模型。取消流式请求后保留已显示的回答。


主代理可以用 `agent` 工具把任务交给子代理。子代理在自己的会话中工作，有自己的系统提示和工具集，只有最终报告会返回，从而把漫长的搜索挡在主上下文之外。同一次响应中启动的多个子代理并行运行。`agent`、`message_agent`、`stop_agent` 和 `wait_tasks` 只能直接调用，不能写进 [`code`](#code-mode) 脚本，脚本超时或出错因此不会丢掉报告。

- **`explore`**（内置）：在本地文件中查明问题，不做修改。工具有 `grep`、`glob`、`read` 和只读的 `code`。
- **`general-purpose`**（内置）：拥有主代理全部工具（`bash`、`edit`、`write`、MCP 工具等，受同一沙箱约束）的编码代理，用于多步调研或范围明确的修改。子代理共享工作目录，因此主代理会被要求给每个修改文件的子代理分配各自的文件。
- **`fork`**（内置）：主代理的一个副本，带着整段会话、相同的 system 提示词、工具和模型启动，用于需要会话中已有信息的支线任务。它的请求与主代理以相同的前缀开头，会从提示词缓存读取，所以即使上下文很长，启动 fork 也很便宜。它的第一条消息先回应启动它的那次回复中的工具调用（启动它的那个调用会说明它是 fork），再给出任务。为了保持前缀相同，它的工具列表里也有子代理工具，但在 fork 里调用会被拒绝。
- **自定义代理**：`.harness/agents/` 或 `.claude/agents/`（项目或 `~`）中的 Markdown 文件（先找到的优先，与内置代理同名的文件会覆盖内置项）：

  ```markdown
  ---
  name: reviewer
  description: Reviews the current diff for bugs. Use after making changes.
  tools: read, grep          # 可选；`mcp__server__*` 匹配前缀
  disallowedTools: write     # 可选；它永远拿不到的工具，写法与 `tools` 相同
  permission: read-only      # 默认；`write` 允许 bash/edit/write 和非只读的 MCP 工具
  model: claude-sonnet-5     # 可选
  effort: low                # 可选；思考力度（low … max）
  autoCompactWindow: 100000  # 可选；按这么大的窗口压缩它的会话
  isolation: worktree        # 可选；除非调用另行指定，否则在 git worktree 中运行
  ---
  You are a code reviewer...
  ```

- **自定义代理默认只读**：只读代理只会获得标记为只读的工具（`read`、`grep`、`glob`、`lsp`、`skill`，以及服务器设置了 `readOnlyHint` 的 MCP 工具），即使它的 `tools` 列表写了其他工具也不行。`tools` 用于进一步收窄。没有 `bash` 的代理也不会获得 `bash_output` 和 `kill_shell`，因为它没有后台命令。`agent` 工具按每种代理实际拿到的工具标注它是只读还是能修改文件，描述截断到 400 个字符。
- 子代理不能再启动子代理。它们的文件读取使用自己的追踪器，因此不会计入主代理 `edit` 和 `write` 所需的已读记录。
- 模型：代理的 `model`，否则 `subagent_model` / `HARNESS_SUBAGENT_MODEL`，否则会话当前使用的模型（包括 `/model`、`/effort` 切换之后）；任意 `<provider>/<model>`。Claude Code 的 `sonnet`、`opus`、`haiku` 别名视同未设置，与 `inherit` 相同。思考力度：`agent` 调用的 `effort`，否则代理自己的，否则会话的。
- 工具可以用 Claude Code 的名称（`Read`、`Bash`、`KillShell`），会映射为 harness 自己的工具（`LS` 映射为 `glob`）。harness 用不了的 `name`（例如带空格的，Claude Code 允许）会改用文件名。
- `/agents` 列出可用类型。

### 后台子代理与后续追问

- **前台**（默认）：`agent` 调用会等待报告。等待期间你发来消息，结束的是等待，不是子代理：主代理先读你的消息，报告稍后送达。中断本轮会停止它正在等待的子代理，主代理会随你的下一条消息得知，并可以让它们继续。
- **后台**（`run_in_background: true`）：调用立即返回子代理的 `agent_id`，主代理继续工作。子代理完成后，报告随主代理的下一次请求送达：在一轮之中，就跟在当时正在运行的工具调用结果之后（如果模型正在写回答，它会继续而不是结束本轮）；本轮结束之后，则单独开始一轮。REPL 在提示符为空时开始这一轮；已经输入的内容不会丢失，报告改为随你的这条消息一起送达。一次性模式会等后台子代理结束再退出（期间显示每个子代理最近的一次调用），桌面任务在空闲时开始这一轮。中断本轮时后台子代理继续运行。
- **报告**：每份报告只送达主代理一次，要么作为等待它的调用的结果，要么随之后的消息到达。退出程序前没送到的报告，会在恢复会话后随你的下一条消息送达。
- **后续追问**：每个子代理都保留自己的会话，并随主会话一起保存。`message_agent` 让已完成、失败或已停止的子代理带着原有的上下文、模型、工具和 worktree 继续，重启之后也可以；仍在运行的子代理会在下一步读到这条消息。两种情况下调用都会等待随后的报告，带 `run_in_background` 则立即返回。`stop_agent` 停止子代理，它已做的修改会保留。`agent_id` 由类型和序号组成，例如 `explore-2`。
- `/tasks` 列出本会话的子代理；`/stop <id>` 停止一个，`/stop` 停止所有运行中的。你停止的子代理会随你的下一条消息告知主代理。桌面端每张子代理卡片都有停止按钮。
- 同时运行的代理（主代理、它的子代理、桌面任务）逐个修改文件：如果某个文件在本代理读过之后被另一个代理改过，`edit` 和 `write` 会拒绝修改，而不是覆盖对方的改动（依据修改时间、大小和内容哈希判断，因为 Linux 常给相隔一毫秒的两次写入同一个时间）。`write` 覆盖文件前必须完整读过该文件：部分读取（带 `offset` / `limit`，或超出单次读取上限）只允许对看到的部分使用 `edit`。`edit` 和 `write` 先写同目录下的临时文件再重命名，所以读方不会看到写了一半的文件；已有文件的权限会保留，符号链接仍是符号链接。
- **worktree 隔离**：`agent` 调用带上 `isolation: "worktree"`，或代理定义的 frontmatter 写了 `isolation: worktree`（调用未覆盖时），子代理就在自己的 git worktree 中工作：从当前检出的提交新建分支 `harness/<name>`（`worktree.base_ref: "default"` 使用 `origin/HEAD`，取不到时用 `HEAD`），默认放在 `~/.harness/worktrees`（`worktree.root` 可改），并且位于仓库中相同的子目录。它只能看到已提交的文件，看不到未提交的改动。它会得到匹配 `worktree.copy` 或仓库 `.worktreeinclude` 的 gitignore 文件、主检出中 `worktree.symlink_directories` 的目录，再运行 `worktree.setup` 命令。它受约束：`edit` 和 `write` 拒绝主检出或其他 worktree 中的路径，`bash` 不能 `cd` 进去，也不能用 `git` 指向那里（开启沙箱时写权限也只在当前 worktree 和提交所需的共享 git 元数据，主检出的 index/HEAD、config 和 hooks 保持只读）；只有开启沙箱时，自己打开绝对路径的程序才会被拦住；MCP 工具和 hooks 同样不在沙箱内，仍可能写绝对路径。一轮结束时，什么都没改的 worktree 会被删除，除非子代理还有后台命令在那里运行；分支本身有提交时永远不删。进程被强行杀死会留下 worktree；下一个创建 worktree 的进程会清理其中没有改动的（连同分支），并清除目录已被删掉的 worktree 的登记和没有提交的分支（所有权文件在 `~/.harness/worktree-owners`，对沙箱隐藏；只有 worktree 的 `.git` 仍指向原仓库时才会在其中运行 git，且关闭 fsmonitor，清理时还关闭 hooks）。否则报告会说明改动在哪里（文件、提交、实际检出的分支、未跟踪文件）以及如何审阅、合并和删除，由主代理决定；没做完就被停止的子代理会原样保留 worktree，并告诉主代理它在哪里。用 `message_agent` 追问时会继续在同一个 worktree 中工作；已保存的会话恢复时回到它启动时所在的目录，不会自动回到 worktree。`harness --worktree[=NAME]` 可以在 worktree 中启动会话；桌面任务也可以在 worktree 中启动，其子代理会继承。它需要一个至少有一次提交的 git 仓库；它的 `lsp` 工具会为 worktree 自己的根目录启动语言服务器。
- 每个会话最多同时运行 8 个子代理。`/clear`、`/resume`、删除桌面任务或退出程序会停止运行中的子代理。它们随所属会话保存（CLI 在 `~/.harness/sessions/<id>.subagents/` 下），工作期间至少每 30 秒保存一次，恢复会话后仍然可用。旧版本没有保存对话的子代理只能查看，不能继续。

### 会话编排

在 Full 工具模式并启用子代理时，桌面任务的主代理还会得到六个 `session_*` 工具，用来操作同一工作区里的其他会话（任务）：`session_create`、`session_list`、`session_send`、`session_wait`、`session_read` 和 `session_stop`。一个会话可以把工作分发给其他会话、给运行中或空闲的会话发消息（在下一步引导它，或开始新一轮）、等待一轮结束、读取它的最新回复或最近的消息，以及停止正在运行的一轮（已保存的会话保留）。子代理不会得到这些工具。

- **项目归属**：每个会话都可以属于一个项目（`project_id`，在 `POST /api/tasks` 创建任务时指定，或用 `POST /api/sessions/{id}/project` 修改）。`session_create` 默认继承调用会话的项目，也可以自己传 `project_id`；`session_list` 可按项目或运行状态筛选；工具结果带有每个任务的 `project_id`。
- **不阻塞**：`session_create` 立即返回新的 `session_id` 和 `task_id`，新会话并行运行。它这一轮结束时，带状态和最新回复的 `<session-notification>` 报告会推入创建它的会话的收件箱，在调用方空闲时为其开始一轮（与后台子代理的报告相同）。`session_wait` 始终不阻塞，立即返回状态快照；创建者在取回已完成子会话的快照（`active: false`）时会确认掉该子会话尚未消费的完成报告，避免再次唤醒创建者，第三方会话查询不会消费创建者的报告。同一会话的重复完成报告会替换尚未消费的条目，而不是排队多条。
- **工作区与项目**：*工作区*是桌面打开的文件夹（侧栏顶部切换）；*项目*是按 `project_id` 归组的一组会话（侧栏的「项目」列表与概览）。两者不是一回事：一个工作区里可以有多个项目。
- **协调者入口**：项目从独立的「新建项目」入口创建，而不是普通聊天。它创建一个协调者任务（`POST /api/tasks` 带 `orchestrator: true`），只拿到 `session_*` 工具和只读文件工具，自己不改文件、不跑命令：提示词要求它把每项工作都用 `session_create` 派发出去（每项独立工作一个会话），未指定时自动生成项目 id，派发的会话继承该项目。普通聊天也保留 `session_*`，用于把独立的事交给会话；提示词会告诉模型什么时候用子代理（本对话内、临时报告），什么时候用会话（独立可见的对话）。
- **项目概览**：`GET /api/sessions/overview` 提供项目级视图：按 `project_id` 分组列出会话，每个会话带 `status`、是否 `waiting_on_user`（有待处理的权限确认或提问）、`last_text` 与 `orchestrator` 标记，每组还有 `running` 和 `waiting_on_user` 计数。

## 插件（Plugins）

插件采用 [Claude Code 的格式](https://code.claude.com/docs/en/plugins-reference)：一个目录，打包了技能、命令、子代理、hook、MCP 服务器和语言服务器，通常从插件市场（在 `.claude-plugin/marketplace.json` 中列出插件的仓库）安装。[Codex 的插件](https://developers.openai.com/codex/plugins/build)也能加载（见下文）。`harness plugin` 负责安装和管理（REPL 中的 `/plugins …` 作用相同）：

```sh
harness plugin marketplace add your-org/plugins   # owner/repo、git URL（#ref 指定分支或 tag）、目录或 marketplace.json
harness plugin install fmt@team                   # 拉取、启用，并询问它需要的设置
harness plugin list --available                   # 已安装的插件，以及已知市场提供的插件
harness plugin disable fmt@team                   # 另有：enable、uninstall [--keep-data]、configure、update
harness plugin marketplace remove team            # 另有：marketplace list；add --auto-update
harness --check-plugins                           # 全部加载一遍，说明哪些加载了、哪些没有，然后退出
```

这些命令修改[配置](#配置)，文件的其余部分保持原样；插件在配置中用 Claude Code 的键、以 `<plugin>@<marketplace>` 启用，也可以手工编写：

```json
{
  "enabledPlugins": {
    "commit-commands@claude-plugins-official": true,
    "fmt@team": true
  },
  "extraKnownMarketplaces": {
    "team": { "source": { "source": "github", "repo": "your-org/plugins" }, "autoUpdate": true }
  },
  "pluginConfigs": {
    "fmt@team": { "options": { "line_width": 100 } }
  }
}
```

- `claude-plugins-official`（[anthropics/claude-plugins-official](https://github.com/anthropics/claude-plugins-official)）和 Codex 的 `openai-curated`（[openai/plugins](https://github.com/openai/plugins)）无需声明即可使用；Codex 的个人市场 `~/.agents/plugins/marketplace.json` 也一样，按它自己声明的名字使用。其他市场可以来自 `github`（`repo`、`ref`、`path`）、`git`（`url`、`ref`、`path`）、`directory`（`path`，原地读取，修改在下次启动时生效）或 `file`（指向 `marketplace.json` 的 `path`）。
- 市场还支持 `url`、`settings`、`npm` 和 Git `sparsePaths`。插件来源包括本地路径、Git、npm、归档和经明确批准的安装命令。Git 与 npm 操作设有超时。
- 启动时使用 `~/.harness/plugins` 下的缓存。使用 `harness plugin install 名称@市场`、`harness plugin update` 或 `/reload-plugins` 拉取缺失内容。更新会保留运行中会话仍在使用的版本。
- 设置了 `"autoUpdate": true`（`marketplace add --auto-update`）的市场每次启动时在后台连同其插件重新拉取，新版本从下次启动起生效，经过记录在 `~/.harness/plugins/auto-update.log`。不设置时，版本只在你更新时变动。
- 插件的数据目录（`${CLAUDE_PLUGIN_DATA}`）是 `~/.harness/plugins/data/<id>`；`uninstall` 会删除它，除非加上 `--keep-data`。
- `--plugin-dir PATH` 接受插件目录、含多个插件的目录或 ZIP。`--plugin-url URL` 支持 Git 和 HTTPS ZIP。用 `harness plugin validate PATH [--strict]` 可检查插件而无需启动服务器。

插件的各个部分都以插件名命名，与 Claude Code 相同：

| 部分 | 位置 | 名称 |
|---|---|---|
| 技能 | `skills/<name>/SKILL.md`，加上清单 `skills` 中的目录 | `/<plugin>:<name>` 及 `skill` 工具 |
| 命令 | `commands/**/*.md`，或清单 `commands` 指定的内容（文件、目录，或名称到 `source` 文件或 `content` 的映射） | `/<plugin>:<name>`（子目录会多一段：`/<plugin>:db:migrate`）；除非设置 `disable-model-invocation`，模型也可以把它们当作技能加载 |
| 代理 | `agents/**/*.md`，或清单的 `agents` | `<plugin>:<name>` [子代理](#子代理subagents) |
| Hooks | `hooks/hooks.json` 加上清单的 `hooks` | 与你的 hook 一起运行（见 [Hooks](#hooks)） |
| MCP 服务器 | `.mcp.json` 加上清单的 `mcpServers` | `plugin:<plugin>:<server>`，工具名 `mcp__plugin_<plugin>_<server>__<tool>` |
| 语言服务器 | `.lsp.json` 加上清单的 `lspServers` | `lsp` 工具（见[语言服务器](#语言服务器)） |
| 可执行文件 | `bin/` | 加到模型所运行命令的 `PATH` 中，排在你自己的目录之后；系统提示词会列出它们 |

- `.claude-plugin/plugin.json` 可以省略；没有它时由市场条目代替，插件名取目录名。清单中的路径必须位于插件目录之内。
- Codex 和 Cursor 的目录结构同样识别：`.agents/plugins/marketplace.json` 或 `.cursor-plugin/marketplace.json` 中的市场目录（其中的路径从包含 `.agents/` 的目录算起）、`local` 来源和带 `path` 的 `url` 来源、`.codex-plugin/plugin.json` 或 `.cursor-plugin/plugin.json` 清单，以及根目录下的 [Agent Plugins](https://agent-plugins.org) `plugin.json`（技能在 `skills/`，MCP 服务器在 `mcp.json`，hook 在 `extensions."com.openai"` 下）。hook 和 MCP 服务器也会拿到 Codex 的 `PLUGIN_ROOT` / `PLUGIN_DATA`。Codex 的 apps（ChatGPT 连接器）会被略过；它的 MCP 设置中保留 `cwd`（在插件目录内解析），注释和超时设置则丢弃。
- `${CLAUDE_PLUGIN_ROOT}` 和 `${CLAUDE_PLUGIN_DATA}`（或 `${PLUGIN_ROOT}` 和 `${PLUGIN_DATA}`）会在 hook 命令、MCP 与语言服务器配置以及技能、命令和代理的文本中被替换；hook 和 stdio MCP 服务器、语言服务器还会以环境变量的形式拿到它们。
- 插件的 `userConfig` 声明它需要的设置（`type`：`string`、`number`、`boolean`、`directory` 或 `file`；`title`、`description`、`default`、`sensitive`）。`install` 和 `configure` 会逐项询问；答案存入配置的 `pluginConfigs`，但 `sensitive` 的存到 `~/.harness/plugins/secrets.json`（仅你可读）。它们替换 hook 命令、MCP 与语言服务器配置中的 `${user_config.<key>}`，非敏感的也替换技能、命令和代理文本（模型会读到）中的；hook、MCP 与语言服务器还会以 `CLAUDE_PLUGIN_OPTION_<KEY>` 环境变量拿到它们。缺少答案且没有默认值的插件照常加载，但会给出警告，提示运行 `harness plugin configure`。
- 插件代理按 Claude Code 的方式获得 `tools`，即这份列表就是代理能用的全部工具：除非声明 `permission: read-only`，否则可以写（`bash`、`edit`、`write`），不写 `tools` 则获得除子代理工具外的全部工具。这和你的[自定义代理](#子代理subagents)默认只读不同：插件是你启用的，它的代理也是按这套规则写的。harness 没有的工具（`TodoWrite`、`NotebookEdit`）会被跳过；`WebFetch` 对应 `web_fetch`，`WebSearch` 对应 `deepseek_search`。由于插件的技能、命令和代理用的是 Claude Code 的工具名（`Task`、`Bash`、`Read` 等），系统提示词（插件代理的也一样）会说明每个名字在这里对应哪个工具，以及哪些没有对应工具。
- 插件支持 MCP 包（`.mcpb`、`.dxt`）和 OAuth。`userConfig` 校验类型、`multiple`、`options`、`min` 和 `max`。同名插件会给出警告。暂未支持自动安装依赖、输出样式、监控、频道、主题、工作流、插件默认设置和 ChatGPT 连接器。
- `/plugins`（以及桌面端的环境页）列出每个插件提供的内容、被略过的部分，或它未能加载的原因。`harness --check-plugins`（也可加 `--plugin-dir`，用来试正在编写的插件）不启动会话，加载所有已启用插件、启动它们的 MCP 服务器、检查语言服务器的命令是否存在，说明哪些加载了、哪些被略过及原因；有插件或服务器失败时以非零退出码退出。
- `/reload-plugins` 重新读取配置，重新加载插件、技能、命令、代理和 hook，以及插件的 MCP 服务器。一个会话的工具和系统提示词保持不变（这是提示词缓存的前缀），所以新内容对下一个会话生效：当前会话还是空的则立即生效，否则从 `/clear` 或 `/resume` 起生效。provider、沙箱和你自己的 MCP 服务器需要重启才生效，桌面端也需要重启。
- 插件会运行命令（hook、MCP 与语言服务器、命令中的 `!` 行），因此只有你的配置和命令行可以启用插件，项目不行。

### 从零安装一个插件

插件市场就是一个列出插件的目录（或仓库）。先建一个市场，里面放一个带命令、hook 和一项设置的插件：

```sh
mkdir -p ~/my-plugins/.claude-plugin ~/my-plugins/hello/.claude-plugin ~/my-plugins/hello/commands ~/my-plugins/hello/hooks
cat > ~/my-plugins/.claude-plugin/marketplace.json <<'EOF'
{ "name": "mine", "owner": { "name": "me" }, "plugins": [{ "name": "hello", "source": "./hello", "description": "Says hello" }] }
EOF
cat > ~/my-plugins/hello/.claude-plugin/plugin.json <<'EOF'
{ "name": "hello", "version": "1.0.0",
  "userConfig": { "name": { "type": "string", "title": "Your name", "default": "friend" } } }
EOF
cat > ~/my-plugins/hello/commands/greet.md <<'EOF'
---
description: Greet the user
---
Greet ${user_config.name} in one sentence, then list the files in this directory.
EOF
cat > ~/my-plugins/hello/hooks/hooks.json <<'EOF'
{ "hooks": { "SessionStart": [{ "hooks": [{ "type": "command", "command": "echo 'Today is '$(date +%A)" }] }] } }
EOF
```

然后添加市场、安装插件（会询问 `name`）、检查并使用：

```sh
harness plugin marketplace add ~/my-plugins   # added marketplace mine with 1 plugins
harness plugin install hello@mine             # Your name (string) [friend; Enter keeps it]: Ada
harness --check-plugins                       # ✓ hello@mine v1.0.0  1 command, hooks (SessionStart)
harness /hello:greet                          # 或在 REPL 中输入 /hello:greet（REPL 已在运行时先 /reload-plugins）
```

此时配置中启用了 `hello@mine`，并保存了 `"pluginConfigs": {"hello@mine": {"options": {"name": "Ada"}}}`。git 仓库中的市场用同样的方式添加（`harness plugin marketplace add your-org/plugins`），只是会被克隆而不是原地读取。

### 语言服务器

插件的语言服务器（Claude Code 的 `.lsp.json` 格式）为模型提供 `lsp` 工具：

```json
{ "go": { "command": "gopls", "args": ["serve"], "extensionToLanguage": { ".go": "go" } } }
```

- 每个服务器支持 `command`、`args`、`env`、`extensionToLanguage`、`initializationOptions` 和 `settings`（作为 `workspace/configuration` 的回答）；只支持 `stdio` 传输，Claude Code 的超时和重启设置会被忽略。命令需要已经安装：`--check-plugins` 会指出没装的。
- 工具第一次询问某个扩展名的文件时，对应的服务器在工作目录中启动，之后一直运行到 harness 退出（或被 `/reload-plugins` 替换）。它的 stderr 写到 `$TMPDIR/harness-lsp-<server>.log`。
- 工具的操作有 `definition`、`implementation`、`references`、`hover`、`symbols`（文件大纲）、`workspace_symbols`（按 `query`）和 `diagnostics`（文件在磁盘上当前内容的错误和警告；会先把文件的新内容发给服务器）。行号和列号从 1 开始，与 `read` 显示的一致。
- 和 MCP 服务器一样，语言服务器在[沙箱](#沙箱)之外运行；工具会按沙箱的读取规则检查它涉及的文件。它算作只读工具，所以只读子代理也能用。

## 目录结构

- `apps/desktop/`、`apps/web/`、`packages/sdk/` — Electron 主进程、React 界面和共用 HTTP/SSE 客户端；`apps/web/src/runtime.ts` 把运行时阶段映射为等待原因
- `crates/server/src/storage.rs` — 桌面 SQLite 会话后端
- `crates/core/src/runtime/` — 每会话运行时
  - `mod.rs` — 任务登记、阶段、独立于 Agent 锁的实时快照、同文件批次依赖和追加边界等待
  - `dispatcher.rs` — 准入、资源申请、中断策略（`OnSteer`）与执行前撤销
  - `process.rs` — Bash 与 SSH 共用的单一进程生命周期：超时、进程组、沙箱、资源守卫、主动让出与后台交接
- `crates/workspace/src/` — 本地工作区
  - `scheduling.rs` — 共享工作区、文件及命名资源的调度器：原子申请、公平队列、后台冲突快速反馈与取消
  - `workdir.rs` — 子代理自己的工作目录（它的 worktree），工具据此解析相对路径
  - `spill.rs` — 太大无法返回的输出：给模型开头和结尾，全部内容写入文件

- `crates/server/src/main.rs` — 启动：配置、`harness plugin`、`harness provider`、`harness chrome` 和 `--check-plugins`、沙箱，然后是 `setup.rs` 构建的内容；最后进入 CLI 或桌面本地 API
- `crates/core/src/setup.rs` — 会话由什么构成：插件及其技能、代理、hook、MCP 与语言服务器（由 `/reload-plugins` 重建）、用户的 MCP 服务器、工具集和系统提示词；`--check-plugins`；后台自动更新
- `crates/core/src/util.rs` — 共享的小工具：`~/.harness` 的位置、`${VAR}` 展开、JSON 合并、截短文本与时长、随机 token、`--bare`
- `crates/core/src/settings.rs` — 配置文件：位置、`--settings`、解析为各个部分、原地修改
- `crates/server/src/cli/` — 终端前端：启动与 REPL 主循环（`mod.rs`）、一次性模式（`one_shot.rs`）、内置命令及输入行的解析（`parse.rs`）、运行一轮并在其下保留输入框（`turn.rs`）、选择、恢复（并重新显示其结尾）和保存会话（`sessions.rs`）、命令逐行打印的内容（`print.rs`）、`--output-format json` / `stream-json`（`json.rs`）、`!命令`、`/btw`、`/copy` 和 `/export`（`actions.rs`）、询问工具调用（`approve.rs`）、模型提问面板（`question.rs`）、状态栏（`status_line.rs`）、`/rewind`（`rewind.rs`）、斜杠命令打开的键盘面板（`dialog.rs`）、各个无参数命令在面板中显示的内容及在一轮运行期间执行命令（`commands.rs`）、设置模型和 effort 的 `/model` 面板（`model.rs`）、共享的标准输出句柄，让旋转指示器和输入框始终画在输出下方（`output.rs`）、实时显示一轮的进度（`terminal.rs`）、工具调用及其结果的显示方式（`calls.rs`）、保留工具返回结果（`tool_output.rs`）、可搜索的展开会话视图（`transcript.rs`）、一轮运行期间的输入框：其文本、渲染和排队的消息（`input.rs`）、一轮运行期间读取的按键：Esc 和编辑输入框（`keys.rs`）、在调用下方以带行号的 diff 显示文件改动（`diff.rs`）、流式 Markdown 渲染（`markdown.rs`）、显示宽度辅助（`text.rs`）、着色用的具名颜色与样式（`style.rs`）、提示符下方的菜单：命令、项目文件搜索（`menu.rs`）、共享屏幕布局与原生滚动历史（`screen.rs`）、提示符输入、菜单按键、补全、历史、多行输入、Ctrl+V 粘贴和 Esc Esc（`repl.rs`）、从剪贴板读取图片或复制的文件（`clipboard.rs`）
- `crates/server/src/web/` — 桌面本地 API：axum JSON/SSE 服务器（`mod.rs`）、后台任务及其事件日志（`tasks.rs`）、历史对话搜索（`history.rs`）、查看记忆与导入旧记忆（`memory.rs`）；独立浏览器 UI 已移除
- `crates/core/src/agent/` — 代理循环：请求 → 运行工具 → 发送结果 → 循环直到 `end_turn`，以及一轮前后的 hook、失败或取消后对历史的修复 (`mod.rs`)
  - `calls.rs` — 一次响应中的工具调用：PreToolUse hook、权限、并发准入与执行、PostToolUse hook，按调用顺序汇总结果
  - `inbox.rs` — 收件箱，把期间到达的内容交给模型：用户消息（排队/追加）、后台子代理报告和唤醒
  - `steer.rs` — 运行中插入的消息：如何向模型标明、最多等多久，以及没有回应时的提醒
  - `deferred.rs` — 当 MCP 工具的定义会占满上下文的十分之一时，把它们延后到 `tool_search` 之后加载，并告诉模型它们的名字
  - `usage.rs` — `/usage` 显示的按模型统计的 token 数，与子代理共享
  - `compact/` — 上下文压缩：何时压缩与替换历史（`mod.rs`）、总结请求（`summary.rs`）、替换会话的新历史（`handoff.rs`）、Token 估算（`size.rs`）
  - `fold.rs` — 折叠重复的工具结果，缩短旧的会话快照
- `crates/core/src/llm/` — LLM 网关
  - `config.rs` — 由配置和环境变量得到 provider、模型 spec 解析、按 provider/模型的设置
  - `manage.rs` — `harness provider` 与 `/provider …`：通过修改配置添加和移除 provider 与列出的模型、从网关的模型列表同步模型、设置默认模型
  - `anthropic.rs` — Messages API 后端（SSE 转内容块、thinking、提示词缓存、拒答回退、advisor 工具）
  - `advisor.rs` — 顾问：别名、哪些模型可以给哪些模型当顾问、`--advisor`、解析顾问结果块
  - `openai.rs` — Responses API 后端（历史 ⇄ 输入/输出项转换、推理回传）
  - `http.rs` — POST（开启时用 gzip 压缩）、SSE 读取器；标记哪些失败（连接断开、过载、可重试的状态码）之后 `llm::Client` 会重发请求，以及要等多久
- `crates/core/src/memory.rs` — [记忆](#记忆)：文件、提示词中的列表和 `memory_*` 工具
- `crates/core/src/prompt/` — 系统提示词：主代理的模板（`system.md`）及其工具、环境、`AGENTS.md` 和记忆，子代理的提示词（`mod.rs`）；`/init` 的要求（`init.md`）
- `crates/core/src/session/` — 会话保存：会话文件、`--continue` / `--resume` 参数 (`mod.rs`)
  - `checkpoint.rs` — `/rewind` 的检查点：`edit` 和 `write` 修改的文件在每条提示之前的版本，随会话保存；恢复它们
- `crates/core/src/mentions.rs` — `@路径` 的解析与展开为附件块；粘贴图片的附件块
- `crates/core/src/security/` — 限制模型工具调用的机制
  - `permissions.rs` — 权限：配置中的规则、各个模式、哪些调用直接运行、询问或拒绝，以及通过前端询问
  - `shell.rs` — 为规则解读 `bash` 命令：拆分复合命令、去掉包装命令、识别只读的命令
  - `sandbox.rs` — 操作系统沙箱：配置、Seatbelt 配置文件与 bwrap 参数、`read`、`edit` 和 `write` 检查的路径规则
- `crates/core/src/subagent/` — 子代理定义（`explore`、`general-purpose`、自定义文件）、权限、`agent`、`message_agent` 和 `stop_agent` 工具 (`mod.rs`)
  - `worktree.rs` — 子代理和会话的 git worktree、相关设置、隔离约束、创建、结算与删除
  - `runtime.rs` — 一个会话的子代理：前台与后台运行、后续追问、停止、向主代理收件箱报告
- `crates/core/src/extensions/` — 配置及其启用的插件加进来的东西
  - `mcp.rs` — MCP 客户端：服务器配置、连接、`mcp__*` 工具适配器
  - `mcp/oauth.rs` — OAuth 发现、PKCE 登录、凭据存储和刷新
  - `lsp.rs` — 插件语言服务器的 LSP 客户端：配置、按需启动、基于 stdio 的 JSON-RPC、诊断；`lsp` 工具
  - `hooks.rs` — hooks：配置中的 `hooks` 部分、matcher、Claude Code 工具名、运行命令（经过 `sh` 或直接启动）和 prompt hook，并解析其输出
  - `hooks/actions.rs` — HTTP、MCP、只读审查钩子和会话环境文件
  - `skills.rs` — 技能发现、`SKILL.md` frontmatter 解析（含 `context: fork`）、命令、技能的渲染（`$ARGUMENTS`、`` !`command` ``）、`skill` 工具
  - `plugins/` — 插件：配置中的插件市场、`marketplace.json` 与 `plugin.json`、每个插件的技能、命令、代理、hook、MCP 与语言服务器、`userConfig` 的答案，以及未被使用的部分 (`mod.rs`)
    - `fetch.rs` — 从 git 或 npm 拉取到 `~/.harness/plugins` 的市场和插件，按版本存放；更新它们，并删除没有运行中进程使用的旧版本
    - `archive.rs` — 归档下载、大小限制和解包
    - `manage.rs` — `harness plugin` 与 `/plugins …`：通过修改配置（及敏感设置文件）安装、启用、配置和移除插件与市场
- `crates/core/src/chrome/` — 通过扩展使用用户自己的 Chrome：`--chrome`、相关文件的位置、消息的帧格式（`mod.rs`）
  - `tools.rs` — `chrome_*` 工具：schema、输入检查，以及把扩展的回答转成工具输出
  - `client.rs` — harness 这一端：找到浏览器的 host、token、请求及其回答
  - `host.rs` — Chrome 启动的 native messaging host：对扩展走 stdio，对 harness 进程走 Unix socket
  - `install.rs` — `harness chrome`：写出扩展、向找到的浏览器注册 host、查看状态
  - `extension/` — 内嵌在二进制里的扩展：负责标签组、调试器、输入和截图的 service worker（`background.js`），读取页面和填写表单的脚本（`page.js`），`manifest.json`
- `crates/core/src/tools/` — `Tool` trait、注册表和 `FileTracker`（共享的读/改/写状态）
  - `bash.rs` — 通过 `bash -c` 运行命令（超时、`yield_time_ms` 与经 `runtime/process.rs` 的后台交接、大输出经 `spill.rs` 保存）；拒绝自行修改文件的命令（写文件的内联 Python/Node/Perl 脚本、`sed -i`、写入文件的 heredoc 或 `echo`），这些修改应走 `edit` / `write`；当文件工具或 `code` 可用时，也拒绝用于读取、搜索和列出文件的 shell 命令（`grep`、`rg`、`find`、`sed`、`cat`、`head`、`tail`、`ls`、`wc`、`awk`、`git grep`、`git ls-files`），这些应走文件工具或 `code`
  - `code/` — `code` 工具（code mode）：工具本身与可调用的工具、超时、带上调用所返回图片的结果（`mod.rs`）；单独线程上持久的 QuickJS 上下文（`engine.rs`）；脚本能看到的 `tools`、`$`、简写和 `print`（`prelude.js`）；由工具 schema 生成的 TypeScript 签名（`signature.rs`）；把顶层 `let`/`const` 改为 `var`（`rewrite.rs`）
  - `read.rs` — 读取文本文件并带行号（`offset` / `limit` 分页）、提取 Office 文档文本，或读取图片、PDF 供模型查看（PDF 可用 `pdftotext` 回退提取文本）
  - `office.rs` — 原生 OOXML 提取（docx/xlsx/pptx 的表格、公式与缓存值、日期、图表、备注、批注）、经 LibreOffice 的旧格式/OpenDocument 转换，以及 PDF 文本提取
  - `office_author/` — 内置 `office` 创作工具、托管 Python/Node 运行时、LibreOffice 公式重算、版式/OOXML 校验与视觉拼图渲染（同时通过 `harness office-mcp` 提供标准 MCP 服务）
  - `edit.rs` — 把文件中一段精确且唯一的文本替换掉（`replace_all` 则替换全部出现），修改的开销只取决于改动本身；唯一的局部匹配可直接编辑，同一次回复中对同一文件的多个修改按顺序生效
  - `write.rs` — 原子地创建或覆盖文件（写临时文件再重命名）；已存在的文件必须先被完整读取且此后未被修改
  - `question.rs` — `ask_user_question`：校验问题与回答，路由到会话前端
  - `wait.rs` — 等待一个或多个后台命令、子代理
  - `fork.rs` — `fork_session` 工具：把当前会话或一个已保存会话复制成新的独立会话
  - `snapshot.rs` — 登录 Shell 的环境，启动时为模型执行的命令采集一次
  - `shells.rs` — 后台命令（`bash` 的 `run_in_background`）：每个会话的 8 槽集合、输出缓冲、`bash_output` 和 `kill_shell` 工具，退出时通知收件箱
  - `todo.rs` — `todo_write` 工具：模型的待办清单，每次整体发送（未注册，保留以便重新启用）
  - `grep.rs` — 通过 ugrep 的正则搜索（PCRE，遵循 `.gitignore`，`files_with_matches` / `content` / `count` 模式）
  - `glob.rs` — 通过 ugrep 按 glob 模式查找文件（`.gitignore` 与沙箱规则同 `grep`；支持 `{a,b}`；最近修改的在前，最多 `head_limit` 个，默认 100）
  - `tool_search.rs` — `tool_search`：按名字、服务器前缀或关键词加载延后的工具，以 `tool_reference` 块作答
  - `web_fetch.rs` — `web_fetch`：把公开网页转成 Markdown（htmd），只跟随同站重定向，其余写入溢出文件

在官方 Anthropic API 上，工具以 `eager_input_streaming` 声明，因此较大的输入（例如 `write` 的文件内容）会在生成时流式传输。此后 API 不再校验工具输入，所以每个内置工具都把输入解析成严格的结构体（拒绝未知字段），流式 JSON 解析失败的调用不会执行：模型会得到 `INVALID_JSON` 错误结果。MCP 工具保持输入缓冲开启，因此 API 会按服务器提供的 schema 校验其输入。

用 Claude Code 对话记录训练过的模型（例如 GLM）常用 Claude Code 的参数名调用工具，严格的结构体会拒绝这些名字。所以在 hook、权限规则和工具看到调用之前，工具认得的名字会换成它自己的：文件工具的 `file_path` 当作 `path`，`grep` 的 `-i` 当作 `case_insensitive`、`-A` / `-B` / `-C` 当作 `context`（取最大的），`bash` 的 `timeout` 当作 `timeout_ms`，`bash_output` 的 `bash_id` 当作 `shell_id`，`agent` 的 `subagent_type` 当作 `agent_type`。`grep` 的 `-n` 和 `bash` 的 `description` 会被丢掉，以字符串给出的布尔值或整数（`"true"`、`"80"`）按布尔值或整数算。对话历史里保留模型原样发出的调用。

## 添加工具

实现 `tools::Tool`（name、description、JSON schema、异步 `run`；若 Claude Code 的对应工具参数名不同，再实现 `normalize_input`），并在 `ToolRegistry::with_defaults` 中注册。
