# harness

[English](README.md) | [简体中文](README.zh-CN.md)

A minimal coding-agent harness in Rust: a CLI and a desktop app that talk to any mix of LLM gateways speaking the Anthropic Messages, OpenAI Responses or OpenAI Chat Completions protocols (raw HTTP with streaming).

## Requirements

- Rust 1.88+
- [ripgrep](https://github.com/BurntSushi/ripgrep) (`rg`) on `PATH` for the `grep` and `glob` tools
- On Linux: `wl-paste` ([wl-clipboard](https://github.com/bugaevc/wl-clipboard), Wayland) or `xclip` (X11) to paste images, and [bubblewrap](https://github.com/containers/bubblewrap) for the sandbox
- Optional: Poppler's `pdftotext` for the PDF text fallback
- For the desktop app: Node.js 24 and pnpm 10

## Install

```sh
cargo install --path crates/server                  # into ~/.cargo/bin; or --root ~/.local for ~/.local/bin
```

Rerun after pulling changes. While developing, `cargo run --release -- <args>` works the same.

```sh
export ANTHROPIC_API_KEY=sk-ant-...     # or OPENAI_API_KEY, or add a gateway (below)
harness                                 # interactive REPL (/exit to quit)
harness "list the files"                # one-shot
harness --continue                      # resume the latest conversation here
harness --output-format json "..."      # one-shot JSON result for scripts
harness provider add relay              # add an LLM gateway: URL, key, models
harness --help                          # all options
```

The full option list, environment variables and REPL commands are in [docs/cli.md](docs/cli.md).

The desktop app is the other front end. `pnpm install --frozen-lockfile && pnpm install:app` builds and installs `/Applications/Harness.app`; `pnpm desktop` runs a development build (`HARNESS_WORKSPACE="$PWD" pnpm desktop` opens the current checkout). See [docs/desktop.md](docs/desktop.md).

## Configuration

All configuration lives in `~/.harness/settings.json` (or `--settings FILE` / `$HARNESS_SETTINGS`):

```json
{
  "model": "relay-a/claude-opus-5",
  "effort": "high",
  "providers": { "relay-a": { "protocol": "anthropic", "base_url": "https://relay-a.example.com", "api_key": "${RELAY_A_KEY}" } },
  "mcpServers": { "exa": { "url": "https://mcp.exa.ai/mcp" } },
  "sandbox": { "enabled": true }
}
```

| Key | |
|---|---|
| `model`, `subagent_model`, `title_model`, `effort`, `max_tokens`, `context_window`, `providers`, `advisor_model` | models and [LLM gateways](docs/settings.md#llm-gateways) |
| `memory`, `git_status`, `code_mode`, `chrome`, `deepseek` | feature switches |
| `worktree` | how subagent and task worktrees are made ([docs/settings.md](docs/settings.md#worktrees)) |
| `permissions`, `sandbox`, `shell` | [permissions](docs/permissions.md) and the [sandbox](docs/permissions.md#sandbox) |
| `hooks`, `statusLine` | [hooks](docs/hooks.md) and the REPL [status line](docs/cli.md#status-line) |
| `mcpServers`, `enabledPlugins`, `extraKnownMarketplaces`, `pluginConfigs` | [MCP servers](docs/tools.md#mcp-servers) and [plugins](docs/plugins.md) |
| `desktop`, `desktopDisabledSkills`, `desktopDisabledMcpServers`, `ssh` | desktop capability opt-ins and remote shell targets |
| `project_doc_fallback_filenames` | extra [project note](docs/agent.md#project-notes) file names |

Every key is optional; unknown keys are an error. Project configuration is not read, since it could run code or loosen the sandbox; the exact rules are in [docs/settings.md](docs/settings.md). Sensitive plugin answers live in `~/.harness/plugins/secrets.json`, not in the settings file.

## Features

- **CLI and REPL** — one-shot and interactive, streaming Markdown, a command and file menu, slash commands, editable status line, and `--output-format json` / `stream-json` for scripts. [docs/cli.md](docs/cli.md)
- **LLM gateways** — Anthropic Messages, OpenAI Responses and OpenAI Chat Completions behind any number of providers, with per-model settings, retries, prompt caching and an advisor model. [docs/settings.md](docs/settings.md#llm-gateways)
- **Tools** — `read`/`edit`/`write`, `bash` with background commands, ripgrep-backed `grep`/`glob`, a JavaScript `code` tool that calls the other tools, `web_fetch` and DeepSeek search/fetch, the user's own Chrome through an extension, MCP servers, and Office document reading and authoring. [docs/tools.md](docs/tools.md)
- **Permissions and sandbox** — Claude Code-style allow/ask/deny rules and modes, plus an OS sandbox (Seatbelt on macOS, bubblewrap on Linux) for the model's commands. [docs/permissions.md](docs/permissions.md)
- **Hooks** — commands, prompts, HTTP or MCP calls at Claude Code hook events. [docs/hooks.md](docs/hooks.md)
- **Agent behaviour** — context compaction, memory notes, project notes (`AGENTS.md`), skills and commands, subagents with worktrees, session resume, rewind and fork. [docs/agent.md](docs/agent.md)
- **Plugins** — marketplaces and plugins in Claude Code, Codex and Cursor formats, with their skills, commands, agents, hooks, MCP servers and language servers. [docs/plugins.md](docs/plugins.md)
- **Desktop app** — projects, tasks and parallel conversations, a workspace panel with previews, browser and terminal, schedules, history search, and a local JSON/SSE API. [docs/desktop.md](docs/desktop.md) · [API reference](docs/desktop-api.md)

## Repository layout

- `crates/core` — agent runtime, tools, LLM gateways, extensions and security
- `crates/server` — CLI, terminal front end and the desktop local API server
- `crates/workspace` — workspace scheduling, document and Office engine, output spill
- `apps/desktop` — Electron main process; `apps/web` — React UI; `packages/sdk` — shared TypeScript client and types
- `tests/` — integration suites; `scripts/` — build and packaging scripts

Build, test and style commands are listed in [AGENTS.md](AGENTS.md). [docs/layout.md](docs/layout.md) walks through the source tree module by module.

## Documentation

- [CLI reference](docs/cli.md) — options, environment variables, scripting, REPL commands and keys
- [Settings reference](docs/settings.md) — settings keys, LLM gateways, advisor, worktrees
- [Tools](docs/tools.md) — attachments, web access, Chrome, code mode, MCP, large outputs
- [Permissions and sandbox](docs/permissions.md)
- [Hooks](docs/hooks.md)
- [Agent behaviour](docs/agent.md) — compaction, memory, project notes, skills, subagents, sessions
- [Plugins and language servers](docs/plugins.md)
- [Desktop app](docs/desktop.md) · [Desktop local API](docs/desktop-api.md)
- [Source layout](docs/layout.md)
- [Runtime architecture](docs/architecture-runtime.md) · [Refactor and migration notes](docs/refactor.md)
