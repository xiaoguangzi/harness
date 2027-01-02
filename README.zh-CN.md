# harness

[English](README.md) | [简体中文](README.zh-CN.md)

一个用 Rust 写成的最小化编程代理 harness：包含命令行和桌面应用，可以混合使用任意数量的 LLM 网关，只要它们说 Anthropic Messages、OpenAI Responses 或 OpenAI Chat Completions 协议（原始 HTTP + 流式传输）。

## 环境要求

- Rust 1.88+
- [ripgrep](https://github.com/BurntSushi/ripgrep)（`rg`）在 `PATH` 上，供 `grep` 和 `glob` 工具使用
- Linux 上还需要：`wl-paste`（[wl-clipboard](https://github.com/bugaevc/wl-clipboard)，Wayland）或 `xclip`（X11）用于粘贴图片，以及 [bubblewrap](https://github.com/containers/bubblewrap) 用于沙箱
- 可选：Poppler 的 `pdftotext`，用于 PDF 文本回退
- 桌面端需要 Node.js 24 和 pnpm 10

## 安装

```sh
cargo install --path crates/server                  # 安装到 ~/.cargo/bin；或加 --root ~/.local 装到 ~/.local/bin
```

拉取新代码后重新运行即可。开发时 `cargo run --release -- <参数>` 效果相同。

```sh
export ANTHROPIC_API_KEY=sk-ant-...     # 或 OPENAI_API_KEY，或添加一个网关（见下文）
harness                                 # 交互式 REPL（/exit 退出）
harness "list the files"                # 一次性执行
harness --continue                      # 恢复当前目录最近一次对话
harness --output-format json "..."      # 供脚本使用的一次性 JSON 结果
harness provider add relay              # 添加 LLM 网关：URL、密钥、模型
harness --help                          # 查看全部选项
```

完整选项、环境变量和 REPL 命令见 [docs/cli.md](docs/cli.md)。

桌面端是另一种前端。`pnpm install --frozen-lockfile && pnpm install:app` 会构建并安装 `/Applications/Harness.app`；`pnpm desktop` 运行开发版（`HARNESS_WORKSPACE="$PWD" pnpm desktop` 打开当前仓库）。详见 [docs/desktop.md](docs/desktop.md)。

## 配置

全部配置都在 `~/.harness/settings.json`（或 `--settings FILE` / `$HARNESS_SETTINGS`）：

```json
{
  "model": "relay-a/claude-opus-5",
  "effort": "high",
  "providers": { "relay-a": { "protocol": "anthropic", "base_url": "https://relay-a.example.com", "api_key": "${RELAY_A_KEY}" } },
  "mcpServers": { "exa": { "url": "https://mcp.exa.ai/mcp" } },
  "sandbox": { "enabled": true }
}
```

| 配置项 | |
|---|---|
| `model`、`subagent_model`、`title_model`、`effort`、`max_tokens`、`context_window`、`providers`、`advisor_model` | 模型与 [LLM 网关](docs/settings.md#llm-gateways) |
| `memory`、`git_status`、`code_mode`、`chrome`、`deepseek` | 功能开关 |
| `worktree` | 子代理和任务 worktree 的创建方式（[docs/settings.md](docs/settings.md#worktrees)） |
| `permissions`、`sandbox`、`shell` | [权限](docs/permissions.md)与[沙箱](docs/permissions.md#sandbox) |
| `hooks`、`statusLine` | [hooks](docs/hooks.md) 与 REPL [状态栏](docs/cli.md#status-line) |
| `mcpServers`、`enabledPlugins`、`extraKnownMarketplaces`、`pluginConfigs` | [MCP 服务器](docs/tools.md#mcp-servers)与[插件](docs/plugins.md) |
| `desktop`、`desktopDisabledSkills`、`desktopDisabledMcpServers`、`ssh` | 桌面端能力开关与远程 shell 目标 |
| `project_doc_fallback_filenames` | 额外的[项目说明](docs/agent.md#project-notes)文件名 |

所有配置项都可省略；未知配置项会报错。项目级配置不会被读取，因为它可能执行代码或放宽沙箱，具体规则见 [docs/settings.md](docs/settings.md)。插件的敏感答案保存在 `~/.harness/plugins/secrets.json`，不写入配置文件。

## 功能

- **命令行与 REPL**：一次性与交互式两种模式、流式 Markdown、命令和文件菜单、斜杠命令、可自定义状态栏，以及供脚本使用的 `--output-format json` / `stream-json`。见 [docs/cli.md](docs/cli.md)
- **LLM 网关**：任意数量供应商，支持 Anthropic Messages、OpenAI Responses 和 OpenAI Chat Completions，可按模型设置、失败重试、提示词缓存，以及可选的顾问模型。见 [docs/settings.md](docs/settings.md#llm-gateways)
- **工具**：`read`/`edit`/`write`、带后台命令的 `bash`、基于 ripgrep 的 `grep`/`glob`、可调用其他工具的 JavaScript `code` 工具、`web_fetch` 与 DeepSeek 搜索/抓取、通过扩展使用用户自己的 Chrome、MCP 服务器，以及 Office 文档的读取与创作。见 [docs/tools.md](docs/tools.md)
- **权限与沙箱**：Claude Code 风格的 allow/ask/deny 规则与模式，以及针对模型命令的操作系统沙箱（macOS 用 Seatbelt，Linux 用 bubblewrap）。见 [docs/permissions.md](docs/permissions.md)
- **Hooks**：在 Claude Code 的 hook 事件上运行命令、提示词、HTTP 或 MCP 调用。见 [docs/hooks.md](docs/hooks.md)
- **代理行为**：上下文压缩、记忆笔记、项目说明（`AGENTS.md`）、技能与命令、带 worktree 的子代理、会话恢复、回退与分叉。见 [docs/agent.md](docs/agent.md)
- **插件**：兼容 Claude Code、Codex 和 Cursor 格式的插件市场与插件，包含技能、命令、代理、hooks、MCP 服务器和语言服务器。见 [docs/plugins.md](docs/plugins.md)
- **桌面应用**：项目、任务与并行对话、带预览/浏览器/终端的工作空间面板、定时任务、历史搜索，以及本地 JSON/SSE API。见 [docs/desktop.md](docs/desktop.md) · [API 参考](docs/desktop-api.md)

## 仓库结构

- `crates/core`：代理运行时、工具、LLM 网关、扩展与安全
- `crates/server`：命令行、终端前端与桌面本地 API 服务器
- `crates/workspace`：工作区调度、文档与 Office 引擎、大输出转存
- `apps/desktop`：Electron 主进程；`apps/web`：React 界面；`packages/sdk`：共享 TypeScript 客户端与类型
- `tests/`：集成测试；`scripts/`：构建与打包脚本

构建、测试与格式检查命令见 [AGENTS.md](AGENTS.md)；源码的逐模块说明见 [docs/layout.md](docs/layout.md)。

## 文档

- [命令行参考](docs/cli.md)：选项、环境变量、脚本输出、REPL 命令与按键
- [配置参考](docs/settings.md)：配置项、LLM 网关、顾问模型、worktree
- [工具](docs/tools.md)：附件、网页访问、Chrome、code mode、MCP、大输出
- [权限与沙箱](docs/permissions.md)
- [Hooks](docs/hooks.md)
- [代理行为](docs/agent.md)：压缩、记忆、项目说明、技能、子代理、会话
- [插件与语言服务器](docs/plugins.md)
- [桌面端](docs/desktop.md) · [桌面本地 API](docs/desktop-api.md)
- [源码结构](docs/layout.md)
- [运行时架构](docs/architecture-runtime.md) · [重构与迁移说明](docs/refactor.md)
