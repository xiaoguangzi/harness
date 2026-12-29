# harness
[English](README.md) | [简体中文](README.zh-CN.md)

A minimal coding-agent harness in Rust. It talks to any mix of LLM gateways that speak the Anthropic Messages, OpenAI Responses or OpenAI Chat Completions protocol (raw HTTP with streaming).

## Requirements

- Rust 1.88+
- [ugrep](https://github.com/Genivia/ugrep) on `PATH` for the `grep` and `glob` tools (`apt install ugrep` / `brew install ugrep`)
- On Linux, `wl-paste` ([wl-clipboard](https://github.com/bugaevc/wl-clipboard), Wayland) or `xclip` (X11) for [pasting images](#pasting-images); macOS needs nothing extra

## Usage

Install once, then run `harness` from any project directory:

```sh
cargo install --path crates/server                  # into ~/.cargo/bin; or --root ~/.local for ~/.local/bin
```

```sh
export ANTHROPIC_API_KEY=sk-ant-...     # or OPENAI_API_KEY, or configure gateways (below)
harness                                 # interactive REPL (/exit to quit)
harness "list the files"                # one-shot
harness -- -v is broken: fix it         # after `--` everything is the prompt (an unknown option is refused)
harness --continue                      # resume the latest conversation here (see below)
harness --worktree=feature "..."        # work in a git worktree of the repository, on branch harness/feature (see below)
harness --sandbox                       # run the model's commands in an OS sandbox (see below)
harness --chrome                        # let the model use your own Chrome through an extension (see below)
harness --permission-mode default       # ask before tool calls that change things (see below)
harness --plugin-dir ./my-plugin        # load a plugin from a directory for this run (see below)
harness provider add relay              # add an LLM gateway, asking for its URL, key and models (see below)
harness plugin install fmt@team         # install a plugin (see below; harness plugin help)
harness chrome install                  # set up the browser extension the chrome_* tools use (see below)
harness --check-plugins                 # report what each enabled plugin loads, and what not
harness --output-format json "..."      # one-shot, printing a JSON result for scripts (see below)
harness --bare "..."                    # start without plugins, hooks, MCP servers, skills or AGENTS.md
harness --advisor opus                  # have the model consult a stronger one at decision points (see below)
harness --help                          # all options
```

Rerun `cargo install --path crates/server` after pulling changes. While developing, `cargo run --release -- <args>` works the same.

| Variable | Default |
|---|---|
| `HARNESS_SETTINGS` | read this [settings](#settings) file instead of `~/.harness/settings.json` (`--settings FILE` wins) |
| `HARNESS_MODEL` | `model` from the settings, then the implicit Anthropic provider’s `anthropic/claude-opus-5` or the first listed model on an enabled provider |
| `HARNESS_SUBAGENT_MODEL` | `subagent_model` from the settings, else the main model |
| `HARNESS_MAX_TOKENS` | `max_tokens` from the settings, else `64000`. DeepSeek defaults to `8192` at low and `16384` at medium (`32768` at medium for windows of at least 256,000 tokens). Provider and model overrides take precedence |
| `HARNESS_EFFORT` | `effort` from the settings, else `medium` for DeepSeek and `high` for other models |
| `HARNESS_ADVISOR_MODEL` | `advisor_model` from the settings, else none; `off` turns it off (`--advisor` wins) |
| `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` | implicit `anthropic` provider |
| `OPENAI_API_KEY`, `OPENAI_BASE_URL` | implicit `openai` provider (Responses API) |
| `HARNESS_SANDBOX` | `1` or `0`: turn the [sandbox](#sandbox) on or off (the `--sandbox` / `--no-sandbox` flags win) |

## Scripting

`--output-format json` makes a one-shot run print a single JSON object on stdout when it is done, and nothing else: `result` (the model's last answer), `is_error` and `error`, `session_id` (for `--resume`), `model`, `requests`, `duration_ms` and `usage` (input, cache read and write, output tokens). `--output-format stream-json` prints one JSON object per line as the run goes: `init` (session, model, cwd, tool names), `text` (each finished block of the answer), `tool_call` and `tool_result` (paired by `id`), `usage` per request, `retry`, `compact`, `hook`, and finally the same `result`. The exit code is 0, 1 on an error, or 130 when interrupted. As in text mode, the run waits for the background work it started.

`--bare` starts lean and predictable: no plugins, hooks or MCP servers from the settings, no skills, commands or custom agents from the directories, and no `AGENTS.md` notes; the providers, the sandbox and the built-in tools and agents stay, and `--plugin-dir` still loads the plugins it names.

```sh
harness --bare --output-format json "list the TODO comments in src" | jq -r .result
```

## Settings

All configuration lives in one file, `~/.harness/settings.json` (or `--settings FILE` / `$HARNESS_SETTINGS`):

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
| `model`, `subagent_model`, `effort`, `max_tokens`, `context_window`, `providers` | models and [LLM gateways](#llm-gateways) |
| `advisor_model` | the [advisor](#advisor) the main model consults |
| `memory` | `false` keeps [memory](#memory) and past conversations out of new ones |
| `git_status` | `false` leaves out the [git snapshot](#project-notes) a conversation starts with |
| `worktree` | how worktrees are made: `root`, `base_ref`, `copy`, `symlink_directories`, `setup` ([worktrees](#subagents)) |
| `code_mode` | `false` takes away the `code` tool: [code mode](#code-mode) |
| `chrome` | `true` gives the model the `chrome_*` tools: [Chrome](#chrome) |
| `deepseek` | `api_key` for the `deepseek_search` and `deepseek_fetch` tools: [web pages](#web-pages) |
| `mcpServers` | [MCP servers](#mcp-servers) |
| `sandbox` | the [sandbox](#sandbox) |
| `desktop` | desktop capability opt-ins and default tool mode, described below |
| `ssh` | preconfigured remote shell targets, described below |
| `permissions` | which tool calls ask first, or are refused: [permissions](#permissions) |
| `shell` | the [environment of the model's commands](#commands-environment) |
| `hooks` | [hooks](#hooks) |
| `statusLine` | the REPL's [status line](#status-line) |
| `enabledPlugins`, `extraKnownMarketplaces`, `pluginConfigs` | [plugins](#plugins) |

Every key is optional, and unknown keys are an error. No project configuration that could run code or loosen the sandbox is read (a project's `.mcp.json` included): a repository could otherwise send requests carrying your API keys to its own server, start MCP commands or hooks, or loosen the sandbox. The project's `.harness/agents`, `.harness/skills`, their `.claude/` counterparts and `.agents/skills` are still read, as they only add prompts (a skill's `` !`command` `` lines run like the model's own `bash` commands, in the sandbox when it is on); a project's `.worktreeinclude` is read only to choose gitignored files to copy into new worktrees. Plugins, whose hooks and MCP servers run commands outside it, are enabled only here. Older versions read `~/.harness/providers.json`, `mcp.json` and `sandbox.json`; the harness warns while they exist, and their contents go under the keys above (`default_model` is now `model`).

A `worktree` section controls the git worktrees [subagents](#subagents) and tasks can work in:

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

`root` defaults to `~/.harness/worktrees`; a relative path is from the directory the harness started in. `base_ref` is `head` (default) or `default` (`origin/HEAD`, falling back to `HEAD`). `copy` (and a repository's `.worktreeinclude`) copies gitignored files from the main checkout, `symlink_directories` symlinks directories from it, and `setup` commands run with `sh -c` in the new worktree's root, outside the sandbox like hooks. A setup failure fails the worktree's creation.

## Desktop local API

The standalone browser UI and `--web` mode were removed; use the desktop app. It starts `harness --desktop`, which serves the JSON/SSE API below on an ephemeral loopback port and prints a handshake line (`url`, `token`, `workspace_id`) on stdout. The Electron renderer talks to it through its own `app://harness` origin; requests need the startup token, must carry that `Origin`, and state-changing requests need an `X-Harness` header. Tasks use the CLI-compatible system prompt, tools and permission rules.

The server starts even without a usable provider, so the first model can be configured in the app. The API can run commands, so it is guarded: every API request needs the token printed in the handshake, requests must carry the `app://harness` origin, and state-changing requests need an `X-Harness` header. The settings file the app saves is readable by its owner only.

| Endpoint | |
|---|---|
| `GET /api/info` | active providers, the configured providers (enabled or not), the settings file, agents, skills, MCP status |
| `POST /api/providers/enabled` `{provider, enabled}` | enable or disable a configured provider, keeping its settings and models; disabling the last one keeps the server up |
| `POST /api/config` `{text}` | validate, save and apply the settings file |
| `GET /api/tools`, `POST /api/tools/{name}` `{input}` | list / call tools |
| `GET/POST /api/tasks` `{prompt, agent?, model?, effort?, subagent_model?, title?, worktree?}` | list / create tasks (`worktree: true` creates one for the task); task summaries include `queued` messages (with `delivery`), `wait`, and a live `runtime` snapshot (`calls` with phase, elapsed, reason, resource owner/holder/queue state or waiting tasks, `processes`, running long-lived MCP `tasks`, and live subagent `agents` with their own runtime and wait) |
| `POST /api/tasks/{id}/fork`, `POST /api/sessions/{id}/fork` | copy an idle task or a saved conversation into a new idle task (also saved as a session), returning the new task summary; an optional `{"turn": n}` (zero-based user prompt) keeps only the messages through the reply to that prompt |
| `POST /api/tasks/{id}/messages` `{prompt, images?, delivery?}`, `/messages/{message}/withdraw`, `/processes/{shell_id}/stop`, `/model` `{model}`, `/effort` `{effort}`, `/subagent-model` `{model}`, `/cancel`; `DELETE /api/tasks/{id}` | drive a task; `delivery` is `steer` (default, requests a boundary now) or `queue` (waits for a natural boundary); `withdraw` takes back an unread message; `/processes/{shell_id}/stop` stops one background command (`shell_N`) or long-lived MCP task (`mcp_N`), and a user stop wakes an idle task for the model; `/cancel` stops the current turn (background commands stay until stopped); `/effort` and `/subagent-model` set the session's effort and subagent model like the CLI's `/model` does (`null` restores the configuration); deleting it also deletes its saved conversation |
| `GET /api/runtime/resources` | cross-session scheduler view `{entries, tasks}`: held/queued resource claims (`resources`, `owner`, `session`, `task`, `agent`, `agent_type`, `background`, `running`), plus all running long-lived MCP tasks across active conversations and subagent runtimes |
| `GET /api/tasks/{id}/runtime`, `/runtime/events?after={seq}`, `/runtime/metrics` | [Runtime v1](docs/architecture-runtime.md#runtime-v1) task snapshot, replayable event stream and session metrics |
| `POST /api/tasks/{id}/runtime/{task_id}/cancel`, `/runtime/wait` | cancel one call or wait for `{task_ids, mode?, timeout_ms?}`. A timeout leaves the tasks running |
| `POST /api/tasks/{id}/runtime/recover`, `GET /api/tasks/{id}/runtime/{task_id}/output` | use `{task_id, action}` to adopt a verified local command (`adopt`) or mark a recovery notice as reviewed (`acknowledge`), and read command output on demand |
| `GET /api/tasks/{id}/subagents`, `GET /api/tasks/{id}/subagents/{agent_id}`, `POST /api/tasks/{id}/subagents/{agent_id}/stop` | list / show one with its transcript / stop the task's subagents; lists include subagents saved with the conversation, and live ones carry their `runtime` snapshot |
| `POST /api/tasks/{id}/permissions/{question}` `{answer, message?}`, `/mode` `{mode}` | answer a `permission` event (`allow`, `always`, `deny`), or set the task's [permission mode](#permissions) |
| `POST /api/tasks/{id}/questions/{question}` `{status, index?, text?}` | answer a `user_question` event: `selected` with a zero-based index, `custom` with text, or `cancelled`; completion emits `user_question_answered` with `status` (`selected`, `custom`, `cancelled`, or `dropped` when the call went away) and `answer` |
| `GET /api/tasks/{id}/events` | server-sent events: the task's log replayed, then live (resumes via `Last-Event-ID`); a `reset` event means what came before no longer shows (after a rewind); `context` events carry `used_tokens`, `context_window_size` and `used_percentage`; `queue` events carry the unread message count, `waiting` marks a task waiting for input, `waiting_tasks` names tasks a `wait_tasks` call is waiting for, and `request_progress` reports model request phases; `runtime` events push live `{runtime, wait}` snapshots (live-only, not replayed), and `status` events carry `{status, model, active, started, elapsed, wait, runtime}` immediately when the wait reason or activity changes |
| `GET /api/tasks/{id}/checkpoints`, `POST /api/tasks/{id}/rewind` `{message, code, conversation}` | the prompts a task can go back to before, and going back |
| `GET /api/sessions`, `POST /api/sessions/{id}/resume`, `DELETE /api/sessions/{id}` | this directory's saved conversations — the same set the CLI's `/resume` lists — going on with one in a task, and deleting one |
| `GET /api/sessions/projects`, `POST /api/sessions/{id}/project` `{project_id}` | sessions grouped by `project_id` (unassigned ones under `null`), and assigning one to a project or clearing it with `project_id: null`; returns the updated session with its `project_id` |
| `GET /api/sessions/overview` | the project overview: sessions grouped by `project_id`, each with its `status`, `waiting_on_user` and `last_text` (stored conversations without a live task are listed as idle), and per-group `running` / `waiting_on_user` counts |
| `GET /api/plugins`, `GET /api/plugins/details?id=…`, `GET /api/plugins/marketplaces`, `GET /api/plugins/available` | the installed plugins in detail (what each adds or why it failed, its settings with whether they are answered — a sensitive answer's value never leaves), one plugin's detail fetched from its marketplace, the marketplaces, and what each marketplace offers |
| `POST /api/plugins/install` `{id, options?, secrets?}`, `/uninstall` `{id, keep_data?}`, `/enable` and `/disable` `{id, enabled}`, `/configure` `{id, options?, secrets?}`, `/update`; `POST /api/plugins/marketplaces/add` `{source, auto_update?}`, `/remove` `{name}` | what `harness plugin …` does, for the desktop app and the browser console: `options` and `secrets` answer a plugin's `userConfig` instead of the CLI asking, and the sensitive answers go to `~/.harness/plugins/secrets.json`; the changes apply at the next start or after the server restarts |

## Desktop app

### Build a standalone macOS app

Install the Xcode Command Line Tools, Rust, Node.js 24 and pnpm 10. Run these commands at the repository root. The first build downloads dependencies and Electron.

```sh
pnpm install --frozen-lockfile
pnpm install:app
open /Applications/Harness.app
```

For subsequent updates, quit Harness with `⌘Q` and run `pnpm install:app`. It rebuilds the app, verifies the signature and installs it at `/Applications/Harness.app`. If verification after replacement fails, the installer restores the original. Each successful upgrade keeps only the previous version in `target/backups/<timestamp>/Harness.app`. Reinstalling the same build preserves that backup. Running `cargo clean` removes it.

To build only, run `pnpm build:app`. The output at `target/Harness.app` includes the release Rust server, Electron main process, web UI and production dependencies for the host architecture. It uses the Cargo workspace version and an ad hoc signature without Apple notarization.

`pnpm test:app` rebuilds the app, copies it outside the checkout and launches it with a temporary home directory to check that the UI can reach the bundled Rust server. It also tests installation, backup rotation and rollback in temporary directories. Tests make no model calls and leave the installed app untouched.

### Electron development build

Use Node.js 24, pnpm 10 and Rust from the repository root. The first launch downloads Electron.

```sh
pnpm install --frozen-lockfile
pnpm desktop
```

`pnpm desktop` gives the terminal back after launch. You can close the shell. Closing a desktop window keeps the workspace, drafts and running tasks alive by default. On macOS, click the Dock icon to reopen the window, right-click to choose a workspace, or press `⌘Q` to quit and stop tasks. On other platforms the window minimizes to the taskbar. Running `pnpm desktop` again reuses the existing instance. For terminal logs during development, build first and run `pnpm --filter @harness/desktop start:foreground`.

Under **设置 → 后台运行**, you can disable background operation on window close and choose when to prevent idle system sleep. By default, Harness does this while any project has running or waiting tasks. Use **只要 Harness 在运行** to stay awake between scheduled tasks at the cost of extra battery use, or **跟随系统** to allow idle sleep. The display can still turn off and lock. Closing the lid, sleeping manually, losing connectivity or quitting can still interrupt tasks. These settings apply to the desktop app only.

On macOS, set `HARNESS_TEST_CHROME` to the executable inside a Chrome for Testing app bundle and run `pnpm test:desktop` to include the live extension test. It uses a temporary browser profile and local test pages. A scripted model gateway alternates reads between Chrome and Electron. The `test:desktop` list also includes `tests/steering.test.mjs`, `tests/runtime.test.mjs`, `tests/runtime-desktop.test.mjs`, `tests/archived-sessions.test.mjs` and the other desktop tests in `package.json`. The protocol, cancellation and replay checks live in `tests/runtime-protocol.test.mjs`. Live model testing requires a separate `HARNESS_TEST_LIVE_MODEL=1` run and consumes provider credits.

Choose **不在项目中工作** (Work outside a project) from the workspace picker above the composer or in the sidebar. All standalone chats use one root, `~/.harness/workspaces/`. Blank chats reuse a hidden draft area. Starting work creates a session subfolder. Closing or archiving preserves files. Deleting the last conversation using a dedicated subfolder permanently removes its attachments and generated files, so save anything you want to keep first. Reopen a chat under **无项目** (No project) to return to its original folder. Drafts and attachments stay in their original workspace when you switch.

The app remembers your last workspace or No project mode. First launch defaults to No project if no workspace is available. Run `HARNESS_WORKSPACE="$PWD" pnpm desktop` to work in the current directory. The app reads existing model settings. Adding a provider updates the user configuration and default model; each configured provider has a switch in the model settings that disables it and collapses its model list without deleting its settings. Desktop sessions live in `~/.harness/data.db`. CLI and legacy Web sessions remain in JSONL. See the [migration notes](docs/refactor.md).

Switch local workspaces at the top of the sidebar or open a conversation under **其他工作区**. Drafts, running tasks and open files stay with their workspace. Switching workspaces never cancels another workspace's running tasks: busy, retained or recently used workspaces (5-second grace period) are kept, and before releasing an idle workspace the app asks its backend whether it still owns running work (active tasks, calls, processes or MCP tasks). Use `⌘N` for a new chat, `⌘K` to search the current workspace and `⌘B` to toggle the sidebar. Use Ctrl on other platforms. In a Git checkout, the regular chat composer's workspace options let you inspect and switch branches.

Choose **新建项目**, enter a goal and optionally name the project. The main conversation coordinates the work. Click a task in the conversation or the **任务** pane to open its thread. Answer questions from the main conversation and inspect permission requests in the relevant thread. On narrow screens, open **任务** from the title bar. **更改** groups tracked file edits by loaded task. Open a saved thread to load its changes.

**最近聊天** lists conversations outside projects. Use **移动到项目…** in the title menu to move a conversation into or out of a project in the same workspace. The main conversation title names the project. Older groups without a recorded coordinator keep their original session roles.

Each turn groups thinking, tool calls and progress updates under **执行过程**. The count in its title is of tool calls that actually ran: each call inside a script counts, the script around them does not, and running, failed and unfinished calls are marked. Subagents are counted the same way. Expand it at any time to inspect calls or click a filename to preview it. It collapses automatically when the task finishes and stays collapsed when you reopen the conversation. The final reply, approval requests and questions stay visible. Scroll up to pause automatic scrolling and use the down arrow to return to the latest message. On wide screens the summary shows changes tracked for the task. Click the project row to review the diff.

When a turn changes files, the reply lists the paths, new files and line counts. Click a filename for its diff or **查看变更** to open the changes tab focused on that turn; the tab also has a turn picker for the whole task's review, including editor saves. Repeated edits count once, from the first version to the last write of that turn. Reviews track workspace writes by file tools such as `write` and `edit`. They exclude Bash, external editors and MCP changes. Older sessions with only pre-edit snapshots show filenames only. Binary files and files over 2 MiB have no text preview.

Open **资料空间** to preview reports, inspect edits or publish versioned local artifacts. Close an open file with the × in the preview header or on its tab; unsaved edits ask for confirmation first. Files dropped into chat are copied and referenced when you send the message. Click a pending file to upload and preview it sooner. The interactive terminal runs your commands directly on the host. Agent Bash calls require approval unless you turn on full access.

Open **浏览器** in the workspace panel to browse HTTP(S) sites. New tabs default to temporary storage. Select **此项目保留** or **跨项目保留** before opening a tab to retain sign-ins for this project or across projects. Review direct file downloads in **下载管理**.

To preview local HTML, choose **在内置浏览器打开** in the file preview, type `outputs/index.html` in the address bar, or ask the agent to open it and check the controls. Workspace HTML paths and matching `file://` URLs open in isolated temporary tabs. Pages can run JavaScript and load static assets such as stylesheets, scripts and images from their directory and its subdirectories. Hidden files, symlinks and files outside the workspace are blocked. For an app with a backend, use its HTTP(S) development server URL.

In **Standard** and **Full**, describe the task directly. The agent prefers the built-in browser for local testing and public pages. It can use the [Chrome extension](#chrome) for existing sign-ins and shared tabs. Both browsers can work in one turn, for example “Compare my shared Chrome tab with localhost:3000.”

Enable **允许自动使用本机 Chrome** in **设置 → 能力**, save and reopen the workspace. Desktop reads `desktop.chrome`, falling back to the user-level `chrome` setting (off by default). You can still request Chrome explicitly when automatic use is off.

- Send `/chrome Read my shared tab` or `/browser Test my local app` even as the first message. Only the selected browser's tools are available for that turn. The next turn returns to automatic selection.
- Use `/browser` alone to show the built-in browser and `/chrome` to check connections. In an existing conversation use `/chrome select <instance>` to choose a profile or `/chrome reconnect` to reconnect.

When you ask the agent to open a page in the built-in browser, the current conversation shows it automatically. **跟随 Agent** is on by default and shows background tabs and newly published artifacts. Turning it off still allows pages the agent explicitly presents to open. The agent can only control temporary tabs it created during this turn. After a successful turn, the last page presented to you stays open under your control. Use **接管** to pause browser commands and **交还控制** to resume. Review the page before returning control, since later snapshots or screenshots may be sent to the model.

Open **插件** in the sidebar or type `/plugins` to manage skills, MCP connectors and plugin packages together. Use `/skills` or `/mcp` to jump to a filter. All three sources start disabled. Changes apply in the current workspace immediately, with busy tasks switching tools after their current turn. Use **重新加载扩展** or `/reload-plugins` in other open workspaces.

- **Skills** can be added from a standalone `SKILL.md`, disabled individually or inserted into chat. Desktop reads `~/.harness/skills`, `~/.claude/skills`, `~/.agents/skills` and user commands in `.harness/commands` and `.claude/commands`. Skills cannot register hooks or change permission grants.
- **MCP connectors** support editing and importing user `mcpServers`, inspecting tools, retrying failed connections and disabling individual servers. When enabled, saving connects automatically. Only add trusted commands, as MCP processes run outside the command sandbox. Desktop-only overrides are stored in `desktopDisabledSkills` and `desktopDisabledMcpServers`.
- **Plugins** share the CLI loader and cache. Select a marketplace to preview and install a package. Plugin skills and commands require skill loading, and plugin agents require subagents. Desktop excludes plugin hooks, MCP/LSP servers and `bin/`, as well as project instructions, skills, plugins and agents.

Use **能力** for full access, subagents and the default tool mode. These changes apply after reopening the workspace. Full access skips individual confirmations for Bash, SSH and file edits while keeping the user's `permissions` rules. Custom agents load from `~/.harness/agents` and `~/.claude/agents`. Desktop removes automatic memory, background starts, initial prompts and worktree isolation from user and plugin agents.

Each desktop MCP server has an eight-second startup budget covering initialization and tool discovery. A timeout retains the failure status and cleans up its stdio process, allowing the window to open. CLI retains its existing connection timeouts.

New tasks default to **Standard**. **Minimal** exposes Bash and background-command controls. **Standard** adds file tools, Code Mode, browser, artifacts, enabled Skills, [memory](#memory) and history search. **Full** adds enabled MCP tools, built-in subagents and configured SSH targets. Tool exposure is independent of approval and stays fixed through provider reload, session resume and forks. The CLI currently resumes legacy and Full JSONL sessions. Continue Minimal and Standard sessions in the desktop client.

You can send a message while a task runs. A message is listed above the composer and joins the conversation once the model reads it; until then you can take it back to edit it. The model replies to it first, then goes on. Messages have two delivery modes: **steer** (Enter, the default) requests a boundary now — a foreground command moves to the background as its `shell_id`, a script stops at that command, and an unfinished model request is given up after a one-second grace and sent again with the message — while **queue** (Option+Enter, Alt+Enter elsewhere) waits for a natural boundary after the current tool batch or reply. Other actions already dispatched may continue. Stop cancels the current turn, kills foreground process groups, repairs the history and keeps unread queued messages; background commands stay until stopped. The activity menu shows running calls and their wait reason (permission, resource, capacity, steering handoff, post hooks, waiting tasks), background processes and running long-lived MCP tasks (`mcp_N`), lets you stop either, and the composer ring shows context use and compacts idle conversations. The sidebar summary shows subagents compactly with status icons and counts; expand it to see each subagent's details and stop controls. Subagent states and transcripts are saved with the conversation and reappear after a restart. Schedules are scoped to the workspace, [memory](#memory) to the repository. See [Runtime and scheduling](#runtime-and-scheduling) and [docs/architecture-runtime.md](docs/architecture-runtime.md) for the full model.

### Project history

**搜索历史对话** in the project task panel searches the visible text of unarchived conversations in this workspace and project, including short Chinese phrases. In a project the model can do the same with `session_search` and `history_read`. Moving or deleting a session changes its search visibility.

Scheduled tasks support one-time or repeating execution while that workspace's backend is running. They retain the normal approvals, do not wake the computer and do not start the app. Missed repeating slots merge into one catch-up run, and an active preceding run delays the next one. A crash after claiming a slot can skip that run. Pausing or deleting a schedule prevents future launches. Stop an already launched conversation separately.

Local execution status and the OS command sandbox appear under **能力** in settings. Configure `sandbox.enabled` to use macOS Seatbelt or Linux bubblewrap. The interactive terminal and MCP processes have their own execution boundaries. SSH is an explicit remote shell tool available in Full mode, while file tools, previews and checkpoints remain local. Add targets to the user settings and reopen the workspace.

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

SSH requires Bash on the remote host, previously trusted host keys and noninteractive key or agent authentication. It uses fixed OpenSSH options with strict host-key checking and no forwarding. The local command sandbox also constrains the SSH client. It provides no remote sandbox, file synchronization or detached-process recovery. Cancellation closes the connection, while detached remote processes may continue.

## LLM gateways

In the desktop app, open **Settings → Models and services** to save a provider before adding any models. Click the trash icon beside a provider and confirm to remove its local settings, listed models and associated model selections across all projects. Other providers keep their copies of the same model IDs. Remove environment providers through their environment variables.

Use the pencil beside a provider to change its protocol, URL, authentication, API key or custom headers. The name stays fixed so model references remain valid. Leave a stored key or header value blank to keep it. If the scheme, host or port changes, re-enter or remove the old credentials.

Harness sends a stable `x-opencode-session` per conversation to official [OpenCode Go](https://opencode.ai/docs/console/go/#where-can-i-use-it) endpoints. For a proxy, set this custom header to `{{session_id}}` to insert the conversation ID at request time. An explicit header takes precedence.

Declare gateways under `providers` in the [settings](#settings). Each one speaks one protocol; models are addressed as `<provider>/<model>`.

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

| Field | |
|---|---|
| `protocol` | `anthropic` (`POST {base_url}/v1/messages`), `openai-responses` (`POST {base_url}/v1/responses`) or `openai-chat` (`POST {base_url}/v1/chat/completions`, also accepted as `chat-completions`); a `/v1` already in `base_url` is not doubled |
| `api_key` | sent as `x-api-key` (Anthropic) or `Authorization: Bearer` (OpenAI); override with `"auth": "bearer"` / `"x-api-key"` |
| `enabled` | default `true`; set to `false` to keep a provider and its models in the settings but stop using them in `/model`, the model picker and new requests. The desktop model settings have a switch for it and collapse the disabled provider's model list |
| `headers` | extra request headers. Requests carry `User-Agent: harness/<version>`, by which gateways that serve several agents (magpie, say) tell the harness's usage apart; a `User-Agent` here replaces it |
| `max_tokens` | output cap: top level, per provider or per model |
| `context_window` | the model's context window in tokens: top level, per provider or per model; the conversation is [compacted](#compaction) before it fills up. Without one, well-known models get theirs (1M for Claude Opus 4.6 and later, Sonnet 4.6 and later, Haiku 5.5 and Fable; 200k for older Claude models; 400k for GPT-5, also behind a gateway's prefix such as `anthropic/claude-…`) and others `200000`; set it when a gateway allows less |
| `effort` | top level or per model: `low`, `medium`, `high`, `xhigh` or `max`. Sent as Anthropic `output_config.effort`, OpenAI Responses `reasoning.effort`, or Chat Completions `reasoning_effort` (not for DeepSeek models, which reject it; use `extra_body` there); `extra_body` still overrides it, e.g. `{"output_config": null}` for a model that takes no effort |
| `extra_body` | merged into every request body, also per model; a `null` removes a default key, e.g. `{"thinking": null}` for a model without adaptive thinking, or `{"include": null}` for a gateway that rejects encrypted reasoning |
| `multimodal` | per model, default `true`: whether the model takes images and PDFs. When `false`, images/PDFs sent by the user are refused with a clear message, and images/PDFs a tool returns are replaced by text placeholders in the request. When adding a model in the desktop app, you can set its context window, output limit, thinking and multimodal support |
| `fallbacks`, `eager_input_streaming` | Anthropic-only API features; default on for `api.anthropic.com`, off for gateways |
| `advisor` | Anthropic only: requests carry the [advisor](#advisor) tool when one is chosen. Default on for `api.anthropic.com`, off for gateways, which may not pass it on |
| `tool_result_media` | Anthropic only: images and PDFs a tool returns (`read`, MCP tools) stay inside its `tool_result`. Default on for `api.anthropic.com`; off for gateways, where they follow the tool results in the same message instead, because many gateways drop them from tool results |
| `prompt_cache` | Anthropic prompt caching, default on: the automatic breakpoint at the end of the conversation, and one on the system prompt, so the tools and system prompt are still read from the cache when the messages before it change (a [compaction](#compaction), `/rewind`, `/clear`, a new session in the same project) and by every subagent of a kind. For an OpenAI provider, requests carry the conversation's id as `prompt_cache_key`, as Codex sends one, so they reach the machines that hold its prefix cached; default on for `api.openai.com`, off for gateways, which may refuse a parameter they do not know |
| `prompt_cache_ttl` | Anthropic only: how long the cache keeps the conversation after its last use, `5m` (default) or `1h`. Writing to the 1-hour cache costs twice the input price rather than 1.25 times, which pays off when you often pause between 5 minutes and an hour |
| `gzip` | gzip-compress request bodies of 1 KiB or more; default on for `api.anthropic.com`, off for gateways, many of which reject it |
| `tool_search` | Anthropic only: [defer MCP tools](#deferred-tools) behind the `tool_search` tool once their definitions would take a tenth of the context window. Default on for `api.anthropic.com`, off for gateways; a model that answers such a request with HTTP 400 or 422 gets it again with every tool in full, and if that works, so for the rest of the run (other models of the provider still defer) |
| `models` | per-model overrides; listed models show in `/model` and Tab completion |
| `sync` | which of the gateway's models `harness provider sync` lists: `{"include": [...], "exclude": [...]}`, patterns where `*` is any run of characters (`/` included) and `?` one, case ignored; a model is taken when it matches an `include` pattern (any, without one) and no `exclude` pattern. The command's `--include` / `--exclude` save it |
| `price` | per model: what its tokens cost in dollars per million, `{"input": 1.25, "output": 10, "cache_read": 0.125}` (`cache_write` too; by default a tenth and 1.25 times the input price, twice it with the 1-hour cache), for the estimate `/usage` shows. Claude models have their list prices built in |

A request that fails in passing (a connection that fails or drops, HTTP 408, 409 or 5xx, a response that breaks off) is sent again up to 3 times, after 1, 2 and 4 seconds; an overloaded or rate-limited API (HTTP 429 or 529, or such an error in the stream) up to 10 times, the wait doubling up to a minute, about five minutes in all. Each wait is shortened by up to a quarter at random, so that many clients failing at once do not all retry at once. A `retry-after` (or `retry-after-ms`) header sets the wait instead; one over 10 minutes is not waited for. Each retry shows as `↻` with its reason.

`${VAR}` / `${VAR:-default}` expand from the environment in `base_url`, `api_key` and `headers`. A spec without a known provider prefix is a model on the current provider, so gateway model names containing `/` (such as `openai/gpt-5`) also work.

`harness provider` edits these settings from the command line (`/provider …` in the REPL does the same, and switches the conversation to the changed setup at once, on the same model if its provider is still there):

```sh
harness provider add relay-b       # asks for the protocol, base URL, API key and models; options skip the questions:
harness provider add relay-b --protocol openai-responses --base-url https://relay-b.example.com/v1 \
  --api-key '${RELAY_B_KEY}' --model gpt-5 --model gpt-5-mini
harness provider model add relay-b/gpt-5 --context-window 400000 --effort high --default   # also --max-tokens
harness provider default relay-a/claude-opus-5
harness provider sync relay-b --include 'gpt-*' --exclude '*-mini'   # list the models its /v1/models gives
harness provider list              # also: remove <name>, enable <name>, disable <name>, model remove <provider>/<model>
```

`add` on an existing provider changes only what its options give (with no options, it asks again, Enter keeping each value). The key is stored as typed, so `${VAR}` (in single quotes on the shell) keeps it out of the file; `--api-key ''` stores none. When there is no working default model, `add` makes its first model the default. Each change says when the setup cannot be used yet, for example without a default model.

`sync` asks the gateway for its models (`GET {base_url}/v1/models` with the provider's key and headers, page by page where it pages them as the Anthropic API does) and makes them the provider's listed models: a model already listed keeps its settings, one without a `context_window` gets the one the list gives (`context_window`, `context_length`, `max_input_tokens` or `top_provider.context_length`) unless the provider sets one for all its models, and listed models the gateway no longer gives are taken off, with a warning when `model` or `subagent_model` was one of them. `--include` and `--exclude` (repeatable) filter the list and are saved as the provider's [`sync`](#llm-gateways), so a later `sync` without them applies the same ones; a filter that leaves no model changes nothing. In the REPL, `/provider sync <name>` or the panel's *Sync models* does the same.

A local gateway that pools several subscriptions and serves both protocols, such as magpie, is two providers on the same address, each syncing the models that suit its protocol:

```sh
harness provider add magpie --protocol anthropic --base-url http://127.0.0.1:3425 --api-key ''
harness provider sync magpie --exclude 'codex/*'
harness provider add magpie-openai --protocol openai-responses --base-url http://127.0.0.1:3425/v1 --api-key ''
harness provider sync magpie-openai --include 'codex/*'
```

Switch models mid-conversation with `/model <provider>/<model>`, or run `/model` without arguments to open the model panel. Its first row shows the main model and the subagents' default: Tab switches which of the two the list sets, ↑/↓ selects a model (with more models than fit, typing filters; Enter takes the highlighted model, filtering alone changes nothing), and ←/→ adjusts the shared session effort (`auto`, `low`, `medium`, `high`, `xhigh`, `max`). Under the list the panel shows the effort, the protocol and the configured context/output limits. Enter applies all previewed changes to this session; Esc cancels them. Subagents can follow the main model or use a separate default; agent-specific models still take priority and existing children keep their original model. Redirected input still prints providers, models and effective settings. `/effort <level>` changes the effort for the rest of the session (kept across `/model`), and `/effort auto` goes back to the configured one. The history is kept in Anthropic form and converted for OpenAI: Responses uses `function_call` / `function_call_output`, `input_image`, `input_file`, stateless requests (`store: false`) and replays reasoning items from their encrypted content; Chat Completions uses `tool_calls` / `tool` messages, `image_url`, `file`, and does not replay reasoning. DeepSeek models behind a Responses gateway that gives no encrypted copy get their earlier reasoning back as plain text; without it they plan from scratch after every tool call. Model-bound blocks (Anthropic thinking, OpenAI reasoning) are only sent back to the model that produced them. Subagents can use a different gateway through `subagent_model` or an agent's `model`.

## Advisor

The advisor is Claude Code's `/advisor`: a second, usually stronger model the main model consults at decision points, such as before committing to an approach, when an error keeps coming back, or before it calls a task done. It is the Anthropic API's server-side advisor tool (beta `advisor-tool-2026-03-01`): the request carries `{"type": "advisor_20260301", "name": "advisor", "model": …}`, the model decides when to call it, and the API runs the advisor on the whole conversation (every tool call and result included) and hands its guidance back to the model before it goes on. A sonnet main model with an opus advisor, for one, does the routine work at Sonnet's price and gets Opus's judgment where it counts.

```sh
harness --advisor opus                  # for this run
```

```json
{ "advisor_model": "opus" }
```

- **Choosing it**: `advisor_model` in the settings, `$HARNESS_ADVISOR_MODEL`, or `--advisor MODEL` for one run, which wins; `off` turns it off. `/advisor` opens a picker; `/advisor <model>` and `/advisor off` set it for the session and save it as `advisor_model`. The aliases are `fable` (`claude-fable-5-2`), `opus` (`claude-opus-5-5`), `sonnet` (`claude-sonnet-5-5`) and `haiku` (`claude-haiku-5-5`); any model id works, sent as written. `/advisor` alone shows it and whether it is used; so do `/model` and the startup banner.
- **When to call it**: left to the tool's own description, models call it too seldom in coding work, so, as Anthropic's advisor docs suggest, a Sonnet main model is told when to consult it (before substantive work once it has its bearings, when stuck or changing approach, before calling a task done) and to weigh its advice, and a Haiku one gets the docs' stricter block for it (consult before the first change); an Opus or Fable one is told nothing, as the docs find Opus calls it at a fitting rate and advise against adding guidance by default. This goes in the next message when the advisor comes into use, not in the system prompt, which stays fixed for the prompt cache; when it goes (`/advisor off`, a model it cannot advise) the model is told that too, and after `/clear` or a compaction it is told again. Subagents go by the tool's description.
- **Pairing**: the advisor must be at least as capable as the model it advises, as the API checks: Opus 5 / 5.5 take a Fable or Opus 5 / 5.5 advisor, Sonnet 5.5 takes Fable, Opus 5 / 5.5 or Sonnet 5.5, Fable 5.2 only Fable 5.2, Haiku 4.5 can be advised but never advises. A pair that doesn't fit, or a model the harness does not recognize, goes without it, and `/advisor` says why. Subagents inherit the advisor and are checked against their own model.
- **Where**: Anthropic providers only, on by default for `api.anthropic.com`. A gateway that forwards requests intact to the Anthropic API needs `"advisor": true` on the provider. If the API refuses the advisor (HTTP 400 naming it), the request is sent again without it, with a warning, and if that goes through, so are later ones on that model for the rest of the run.
- **In the transcript**: the status line says `Advising (model)…` while it reads (the response pauses meanwhile), then `● advisor(model)` with `⎿ Advisor reviewed the conversation`, or `Advisor unavailable (<error_code>)` when the consultation failed; the model then goes on without advice. The newest advisors' advice comes back encrypted, read by the model only; plain-text advice (older advisors) is shown under the call and in Ctrl+O. `stream-json` emits `advisor`, `advisor_result` and `advisor_refused` events, and the desktop app shows them in the task.
- **Cost**: each consultation reads the whole conversation at the advisor's prices. Its tokens are reported apart (`usage.iterations`) and `/usage` lists them under the advisor's own model; the context size is the main model's last request, so a consultation does not bring a compaction forward. The advisor's blocks stay in the history and go back to the model that called it; another model gets plain advice as text and nothing of encrypted advice. Prompt hooks ask their question without the advisor.

## Attaching files with `@`

Mention a path with `@` and its contents are attached to your message, so the model sees them without a tool call:

| Mention | Attaches |
|---|---|
| `@src/main.rs` | the file, line-numbered (first 2000 lines) |
| `@src/main.rs#L10-20` / `#L10` | just those lines |
| `@src/` | a directory listing |
| `@screenshot.png` (png/jpg/gif/webp) | the image |
| `@spec.pdf` | the PDF as a document |
| `@report.docx` / `@budget.xlsx` / `@deck.pptx` | line-numbered extracted text (headings, paragraphs, tables, cells with formulas and cached values, slides with charts and notes) |
| `@"name with spaces.txt"` | quoted paths |

Office files (Word, Excel, PowerPoint, plus legacy/OpenDocument `.doc`/`.xls`/`.ppt`/`.odt`/`.ods`/`.odp`/`.rtf`, converted with LibreOffice when it is installed and the sandbox is off — under the sandbox convert them through `bash` first) are read by the native extractor in `read` as well, with the same line numbers and `offset`/`limit` paging; they are not marked as read for `edit`/`write`. For creating, editing, and verifying `.docx`, `.pptx`, `.xlsx`, and `.pdf` deliverables, Harness provides the built-in `office` tool (available in both Standard and Full tool modes), canonical Office skills (`skills/office/{docx,pptx,xlsx,pdf}/SKILL.md`, also installable via `harness office install-skills`), and a standard stdio MCP server (`harness office-mcp`). Instead of fixed templates, `office` provisions an isolated runtime in `~/.harness/office` (Python `python-docx`/`python-pptx`/`openpyxl`/`reportlab`/`pypdf`/`matplotlib` and Node `pptxgenjs`/`docx`/`exceljs`) with CJK-safe design/OOXML helpers, and provides one-call `verify`/`render` QA (OOXML integrity, headless LibreOffice Excel formula recalculation with zero-error scanning, PPTX/DOCX/PDF layout & CJK font checks, and labeled contact-sheet PNGs returned directly for multimodal visual inspection). A PDF over 20 MB, or a PDF read on a model whose `multimodal` is off, falls back to text extracted with `pdftotext` instead of a document block. Mentions work mid-sentence without spaces (`看看@src/main.rs的代码`); trailing punctuation is ignored. Only existing paths are attached, and an `@` right after an e-mail-style character is left alone, so `me@example.com` stays text. In the REPL, typing `@` opens a file menu under the prompt: it lists the current directory, then searches the project's files (what `git ls-files` lists, or a walk outside git) as you type, best matches first (path prefix, file name, substring, then fuzzy). ↑/↓ select, Tab or Enter fills in the path, and a directory stays open for its entries. Git-ignored entries are hidden unless you type into that directory (`@target/`). Attached text files count as read for the `edit` and `write` tools (a partial attachment, by line range or past the line limit, only for `edit`). The REPL also keeps line-editing history in `~/.harness/history`.

### Pasting images

In the REPL, Ctrl+V pastes the image in the clipboard, such as a screenshot. It is Ctrl+V on macOS too, because Cmd+V belongs to the terminal, which only pastes text. The image shows in the prompt as `[Image #1]` and goes with the message as long as that placeholder is still in it, so deleting the placeholder drops the image. Numbers carry on through the conversation, so a later message can refer back to `[Image #1]`. Files copied in Finder or a file manager are pasted as `@` mentions of their paths instead, and when the clipboard has no image, a note under the prompt says so.

On macOS the clipboard is read through `osascript` (any image type an app puts there). An image whose long edge is over 2576 pixels is scaled down to that, since the API would scale it down anyway, and one still over 3.75 MB (5 MB in base64, the API's limit) is sent as a JPEG. On Linux, `wl-paste` or `xclip` supply PNG, JPEG, GIF or WebP images as they are, up to the same limit.

## REPL

The assistant's Markdown is rendered as it streams (a line at a time; tables are aligned once complete). Tool calls show as `● bash(cargo test)` with the first lines of their result, a foreground subagent's calls are listed under its `agent` call, a background subagent gets a line when it ends, and a spinner shows what is running. Each turn ends with its time, output tokens and context size. When stdout is not a terminal, text is printed as is, without styling or the summary; in one-shot mode errors go to stderr and the exit code is non-zero.

On an interactive terminal, startup claims the current screen and places the conversation at the top, preserving the shell and conversation in native terminal scrollback. The input box stays between two rules at the bottom, while waiting and while a turn runs. Commands and files open a menu below it; the box moves up to make room. One renderer handles text wrapping, cursor placement, menus and resizing, including when `NO_COLOR` disables colors. After a terminal reset or clear, the next edit, resize or running status redraw restores the viewport. What you type while the model works goes into it: press Enter (steer) and the message is listed above the box until the model gets it at the next boundary, which a steer requests right away — a running foreground command moves to the background with its `shell_id`, a script stops at that command, and an unfinished model request is given up after a one-second grace and sent again with the message; if the model was writing its answer, it carries on instead of ending the turn. A message that has not been read yet can be taken back with ↑; the desktop app also queues messages with Option+Enter and offers a withdraw button. `@path` mentions, Ctrl+V and the command and file menus work there too; history only at the prompt. A `/command` that leaves the conversation as it is runs at once, beside the turn, as in Claude Code: `/model`, `/effort`, `/advisor`, `/permissions`, `/help`, `/skills`, `/tools`, `/mcp`, `/agents`, `/tasks`, `/stop` and `/sandbox` (and an unknown command says so). Their panels open in the box's place and stay open if the turn ends meanwhile; a model or effort chosen then is used from the next message, so a turn's requests stay on one model. Other commands (`/clear`, `/compact`, `/rewind`, `/usage`, `!command`, skills and the like) wait for the turn to end. To change your mind, press ↑ on the box's first line (the empty box says so while messages are queued): the messages the model has not got yet come back into the box, ahead of what you typed, to edit and send again, as in Claude Code. If you interrupt the turn, messages the model has not got yet go back into the box, and anything left in the box is still there at the prompt after the turn.

Each completed tool call is printed together with its own result, including repeated calls to the same tool in a concurrent batch. The normal transcript shows a compact preview. Press Ctrl+O or run `/output` to browse the expanded conversation: prompts, reasoning, replies and all retained tool results appear together, with commands above their output. Press `i` or Tab to show/hide full JSON inputs and call IDs. Use ↑/↓ or `j`/`k` to scroll, PgUp/PgDn or Space/`b` to page, Home/End or `g`/`G` to jump to the beginning/end, `/` then Enter to search, and `n`/`N` for the next/previous match. Esc cancels an active search; otherwise Esc, `q` or Ctrl+O closes the viewer. It opens at the bottom and follows new output until you scroll up; `G` resumes following. The footer stays at the bottom. This also works while the model runs without submitting or discarding your input draft. `/resume` restores saved conversation content, and `/clear` clears the viewer. Full returned text means the text retained by the tool; a tool's own output limits still apply (for example, `bash` returns up to 30,000 bytes, see [Large outputs](#large-outputs)). Image/document attachments are labeled rather than decoded in this text viewer.

When an important choice or missing requirement needs your input, the model can call `ask_user_question` instead of ending its reply with options. In the interactive REPL, a question panel replaces the composer: the question, then numbered options with their descriptions under them, the last one (“Type something.”) taking a custom answer. ↑/↓ or Tab selects, Enter submits, and typing switches to the custom answer. The answer then shows under the call in the transcript (`⎿ Answered: …`). Esc cancels without choosing; Ctrl+C interrupts the turn. PgUp/PgDn scroll long questions and descriptions. Your existing composer draft stays intact, and the model continues the same turn with your answer. Each call asks one question with 2–6 options, or free text only; a custom answer is always available. Concurrent questions are shown one at a time in the terminal, including questions from subagents. The desktop app shows the question as one card in the conversation: numbered choices with their descriptions and an “其他回答” field for a custom answer (1–N picks, Enter submits), and once answered the card keeps just the question and the answer; refreshing reconnects to pending questions. This works with the default `bypassPermissions` mode and in plan mode, independently of tool approval. One-shot/JSON runs and redirected input return `unavailable` immediately so the model can present the question in its reply. No cancellation or unavailable response counts as consent.

Interactive command panels take the input box's place and are framed the way it is: a rule carrying the panel's title (and, for a long list or text, where it is scrolled to), the content, a rule, and one line with the keys that do something at that moment. Each item's description sits beside its name when there is room, and the selected one's is shown in full underneath when it doesn't fit; a mark before a name shows the choice in effect (`✓`) or a state (`●` on or running, `✗` failed, `○` off). ↑/↓ (or PgUp/PgDn) selects, Enter takes the selection, → or Tab opens an item's details where it has more to show (↑/↓ scroll them, Esc or ← returns), and Esc cancels or goes back. A list too long to show whole scrolls and filters by what you type; shorter ones take no filter. Bare selection commands open such panels: `/effort`, `/advisor`, `/permissions`, `/resume`, `/rewind`, `/stop`, `/provider` and `/plugins`. `/help` shows the commands and, after Tab, the keyboard shortcuts; it and `/skills` can insert a command into the input box for you to edit before running it. `/tools`, `/agents`, `/mcp` and `/tasks` open lists to look through, where Enter opens the selected item's details; `/usage` (how full the context is, as a bar, and the tokens by model) and `/sandbox` are read-only sheets. `/stop`, `/tasks` and `/skills` just say so when there is nothing to show, and `/rewind` offers to restore the code only when it changed and can be restored. Commands with explicit arguments and redirected input print lines instead; what a command did, or why it did nothing, shows under its line after `⎿`. `/clear`, `/compact`, `/init`, `/reload-plugins` and `/exit` remain direct actions.

| Command / key | |
|---|---|
| `/help` | browse commands (Enter inserts one into the prompt) and, after Tab, the keyboard shortcuts |
| `/model [spec]` | configure main/subagent models and effort, or switch the main model directly to `<provider>/<model>` |
| `/provider [command]` | open provider management;  `/provider add`, `remove`, `model add`, `model remove`, `sync` and `default` work as `harness provider` does and apply at once (see [LLM gateways](#llm-gateways)) |
| `/effort [level]` | choose reasoning effort, or set it directly: `low`, `medium`, `high`, `xhigh`, `max`, or `auto` for the configured one |
| `/advisor [model\|off]` | choose the [advisor](#advisor), or set it directly (an alias such as `opus`, or a model id) or turn it off; saved to the settings |
| `/clear` | start a new conversation |
| `/compact [focus]` | summarize the conversation to free context (see [Compaction](#compaction)); `focus` says what the summary should keep |
| `/resume [id]` | pick up an earlier conversation from this directory (see [Resuming](#resuming-conversations)) |
| `/fork [id]` | copy this conversation or a saved one into a new session; the current conversation stays open and the new id is printed |
| `/rewind` | go back to before an earlier prompt, with the code, the conversation or both (see [Rewinding](#rewinding)) |
| `/memory` | show what is [remembered](#memory) and where the files are; `/memory tidy` has the model propose a cleanup, `/memory on` and `/memory off` turn it on or off |
| `/init [notes]` | have the model write the project's `AGENTS.md`, or improve it (see [Project notes](#project-notes)) |
| `/usage` | show the tokens used since the REPL started, per model (requests, input, cache reads and writes, output; subagents and compaction included, kept across `/clear` and `/resume`), about what they cost for models whose [price](#llm-gateways) is known, and about how much of the context window the conversation takes |
| `/tools` | browse the tools; Enter shows one's full description and input schema |
| `/output` | browse the expanded conversation; also Ctrl+O while running |
| `/skills` | browse discovered skills; Enter inserts an invocation |
| `/agents` | browse subagent types, models, permissions and tools |
| `/tasks` | list the subagents this conversation started (id, status, model, tool calls, time, a running one's latest call) and its [background commands](#background-commands) |
| `/stop [id]` | choose one or all running tasks to stop; an id stops that subagent or background command (`shell_1`) directly (see [Subagents](#subagents)) |
| `/mcp` | browse MCP servers: whether each connected, its tools and its log file |
| `/plugins [command]` | open plugin management;  `/plugins update` fetches their latest versions, and `/plugins install`, `uninstall`, `enable`, `disable`, `configure`, `marketplace …` work as `harness plugin` does (see [Plugins](#plugins)) |
| `/reload-plugins` | load the plugins, skills, commands, agents and hooks again from the settings, for the next conversation: at once if this one is empty, else from `/clear` or `/resume` on |
| `/sandbox` | show what the sandbox allows (see [Sandbox](#sandbox)) |
| `/permissions [mode\|rules]` | choose the [permission mode](#permissions), set it (`/permissions plan`), or list the rules |
| `!command` | run `command` yourself, as the model's `bash` would (in the sandbox when it is on, but without the rule against commands that change files); its output is shown, and goes to the model with your next message. The conversation runtime registers the command and its workspace claim. It waits for exit or Ctrl-C and reports conflicts with background holders promptly |
| `/btw <question>` | ask a side question about the conversation: the model answers from what it already knows, without tools, and neither the question nor the answer is kept in the conversation. One request with the same prefix, so it reads the prompt cache |
| `/copy [n]` | copy the model's last reply (or the `n`th latest) to the clipboard: `pbcopy`, `wl-copy`, `xclip` or `xsel`, else the terminal (OSC 52, which works over SSH where the terminal allows it) |
| `/export [file]` | write the conversation to a Markdown file (`harness-<session>.md` by default): prompts, replies, and each tool call with the start of its result |
| `/<skill> [args]` | run a skill directly (also works one-shot: `harness /greet Bob`) |
| `/exit`, `exit`, Ctrl-D | quit (`exit` or `quit` only when alone on the line) |
| Esc | interrupt the running turn, like Ctrl-C |
| Esc Esc | at an empty prompt: `/rewind` |
| Shift+Tab | the next [permission mode](#permissions): default, accept edits, plan, bypass permissions |
| ↑ while a turn runs | take the queued messages the model has not got yet back into the input box, to edit |
| Ctrl-C | interrupt the running turn: foreground commands and their process groups are killed, background commands keep running (stop them with `/stop`), unread queued messages go back to the input box, and the model is told the request was interrupted (with the results of the calls that had finished, and which ones had not). At the prompt, press it twice to quit |
| `\` at line end, Alt+Enter | continue the message on a new line (Shift+Enter also works when the terminal sends a distinct key sequence) |
| `/` | open the command menu under the prompt; it narrows as you type, ↑/↓ select, Tab fills in, Enter runs. Run `/model` to configure main/subagent models and effort; `/model ` also offers model completion |
| `@` | open the file menu (see [Attaching files](#attaching-files-with-)) |
| Ctrl+V | paste an image from the clipboard (see [Pasting images](#pasting-images)) |
| Ctrl+O | open/close the expanded transcript, including during a running turn |

### Status line

`statusLine` in the [settings](#settings), in [Claude Code's format](https://code.claude.com/docs/en/statusline), puts a line of your own under the input box:

```json
{ "statusLine": { "type": "command", "command": "~/.harness/statusline.sh" } }
```

The command runs each time the prompt opens, through `sh -c` in the working directory and outside the sandbox, like a hook, with JSON on stdin: `session_id`, `transcript_path`, `cwd`, `model` (`id`, `display_name`), `workspace` (`current_dir`, `project_dir`), `version`, `effort`, `context_window` (`context_window_size`, `used_tokens`, `used_percentage`) and `cost` (`total_input_tokens`, `total_output_tokens`). The first line it prints within 5 seconds is shown, colors included; a command that fails shows nothing. For example, `jq -r '"\(.model.display_name) · \(.context_window.used_percentage)% context"'`.

## Commands' environment

Each `bash` command runs in a fresh `bash -c` process in the working directory, so `cd`, `export` and `source` last only for that command. Starting one takes a few milliseconds (`/sandbox` shows what the sandbox adds), little next to a model request, so commands are not kept in a long-lived shell: they stay concurrent, a timeout kills exactly the command and what it started, and nothing one command changes leaks into the next, or into another subagent's or desktop task's.

`bash -c` reads no startup files, so at startup the harness runs your login shell once in the background (`$SHELL -l -i -c 'env -0'`, in your home directory and without a terminal) and gives every command the variables it ends up with: the `PATH` that nvm, pyenv, conda or Homebrew set up in `~/.profile`, `~/.bashrc` or `~/.zshrc`, `JAVA_HOME` and the like, also when the harness was not started from such a shell. The first command waits for it, at most 5 seconds; if it fails or takes longer, commands run with the harness's own environment and the first one says why. `"shell": {"snapshot": false}` turns it off. MCP and language servers and hooks keep the harness's environment.

Commands inherit the harness's environment, except the credentials the harness itself sends: `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY`, `HARNESS_WEB_TOKEN`, and the variables that providers' `api_key` and `headers` and MCP servers' `headers` refer to as `${VAR}`. A script in the repository then cannot read them (and, with the network open, send them away). What MCP servers get in their `env` stays, since tools such as `gh` often share it. To give commands one of them anyway:

```json
{ "shell": { "keep_env": ["OPENAI_API_KEY"], "snapshot": true } }
```

### SSH

Each `ssh` in a command sets up a new connection: a key exchange and authentication that take 0.2 s even to the same machine, and seconds to a distant host. OpenSSH can share one connection instead (about 10 ms per command); put this in `~/.ssh/config`:

```
Host *
  ControlMaster auto
  ControlPath ~/.ssh/cm-%C
  ControlPersist 10m
```

The first `ssh` to a host then leaves a master connection running for 10 minutes, and later ones go through its socket. With the [sandbox](#sandbox) on Linux, a master that a command starts ends with the command (its PID namespace goes), so start it yourself outside the harness, `ssh -fN myhost` in a terminal, and commands will use it. The socket's directory must not be in `deny_read` (choose a `ControlPath` outside `~/.ssh` if you hide that). Note that commands then reach the host through the socket even with `"network": false`, since that blocks network connections, not Unix sockets.

When a command times out, the harness kills the local `ssh`, not what it started on the remote host; run long remote work under `timeout` there, or as a background command.

## Background commands

`bash` with `run_in_background: true` starts a command that keeps running, such as a dev server, a watcher or a long build, and returns its id (`shell_1`) at once. `bash_output` returns what it printed since the last look (stdout and stderr together, the newest 30000 bytes of it; up to 1 MB is kept) and whether it still runs; `kill_shell` stops it and the processes it started. A foreground `bash` (or `ssh`) call with `yield_time_ms` returns a `shell_id` and the output so far when the time elapses, and a steer message hands a running foreground command to the background the same way; the process, its process group, sandbox, original timeout deadline and resource guard are kept without re-running the command. A command that exits by itself is reported to the model, which then gets a turn if it is idle, like a background subagent's report. Background commands run under the same sandbox and file-change rules as other `bash` commands, at most 8 at once per conversation; when all 8 slots are in use, a command waiting to hand off waits in the `capacity` phase for a free slot (withdrawing the steering message revokes the handoff), while starting a new background command is refused. `/tasks` browses them, `/stop shell_1` stops one, and `/stop` lets you choose one or all of them (the model is told); `/clear`, `/resume`, deleting a desktop task or quitting kills them.

Finite background commands default to `background_kind: "task"`. One-shot mode waits for them and background subagents before exiting; interactive and desktop views distinguish waiting for results from completion. Use `background_kind: "service"` for a dev server or watcher, with an explicit `resource` such as `service:web`; services do not hold task completion and must be checked for readiness separately.

When the next step depends on a result, call `wait_tasks` with `task_ids` (shell IDs, subagent IDs or long-lived MCP task IDs such as `mcp_1`; default: all that run), `mode: "any"` or `"all"` (default), and optional `timeout_ms` (default 300000, kept between 10000 and 600000). It suspends without polling the model and returns statuses and the output of commands that ended; the reports of subagents and MCP task results follow it in the same request. Each result reaches the model once. A timeout, new user message, or interrupted wait leaves background tasks running; stop them explicitly when no longer needed. `bash_output` remains an immediate, incremental output check. Required work must be collected before reporting success.

Tool results appear as soon as they finish, paired by call ID, while the model receives one complete batch in call order. Each tool declares its access: read-only tools and read-only commands (`WorkspaceRead`) overlap with each other and with file edits, file changes (`File`) serialize only on the same file, and unknown mutating tools and commands (`Workspace`) serialize on the workspace; `Startup` protects shared startup directories and `Resource` serializes a named resource such as `host:aliyun` or `service:web`. A background command retains its resource guard until it exits or is stopped; a command or file change that has waited about one second for something a background command holds is refused with the resource, its owner and the background `shell_id`, and the model is told to do independent work, wait with `wait_tasks`, or stop it with `kill_shell` (or restart a server as a `service` with its own `resource`), rather than hang for as long as the command runs. Cancelling a waiter revokes its place in line. Set `resource` only for work that can safely overlap the workspace; commands using the same resource serialize. If the agent already knows the exact text, `edit` can match a unique snippet directly against the current file. This requires access to Read without prompting, no pre/post tool hooks and no pending directory instructions. Bulk, whitespace-only and whole-file matches still need a read. A stale read still blocks the edit, and `write` requires a complete read before overwriting a file. These guards coordinate harness tools, not external programs or unnamed remote resources. No command dependencies are inferred; subagents that change files at once can be kept apart with [worktree isolation](#subagents): each working directory is a workspace of its own, so a subagent in its worktree runs commands and changes files beside the main agent and other worktrees, waiting only when it changes a file of the main checkout or calls an MCP tool that may change things (a server is the whole process's). Worktrees share the repository's `.git`, so git commands run at once in several of them can meet a lock file.

## Runtime and scheduling

The activity menu can cancel individual foreground calls. The trajectory panel shows queue, execution, resource, handoff and message response times. SDK clients can use `runtimeEvents()`, `api.runtimeTasks()`, `api.cancelRuntimeTask()`, `api.waitRuntimeTasks()` and `api.runtimeMetrics()`.

The Web and desktop servers save task state, events and metrics in SQLite. After a crash, reopen the conversation and use the activity menu to review interruptions, inspect output, stop a verified local Bash command or adopt it with its original process and timeout. Recovery never replays tool input or grants pending approvals. Check remote SSH and MCP effects before retrying. Output may contain sensitive data. The server keeps up to 64 MiB per command under `~/.harness/runtime-processes` and sweeps inactive logs older than seven days on startup. SDK clients can use `api.recoverRuntimeTask()` and `api.runtimeOutput()`.

The runtime keeps three lifecycles apart: a conversation advances through model requests and history, tasks execute tools and processes, and the workspace scheduler owns resource exclusion. A user message, a parent agent's message or another session talks to the agent through its runtime, not directly to a tool or process. See [docs/architecture-runtime.md](docs/architecture-runtime.md) for the full model and [docs/p2-runtime-roadmap.md](docs/p2-runtime-roadmap.md) for the long-term plan.

- **Messages**: `queue` waits for the current work to reach a natural boundary (after the tool batch or reply); `steer` requests a boundary now (a foreground command moves to the background with its `shell_id`, a script stops at that command, an unfinished model request is given up after a one-second grace and sent again with the message); `stop` cancels the current turn, terminates foreground process groups, repairs the history and keeps unread queued messages. A steered script stops accepting new nested calls, gives the script thread up to 500 ms to exit and collects the results or handles of admitted calls. Background commands and background subagents are not killed by a turn stop; stop them explicitly. Messages not yet read can be withdrawn.
- **Tool dispatch**: every call is registered, then runs `PreToolUse` hooks, permission checks, resource admission, execution and `PostToolUse` hooks; results return in the model's call order while finished calls stream out immediately. Independent tools in one batch progress in parallel; a call waiting for permission, a resource or a slow hook does not block unrelated calls; consecutive edits to the same file keep the model's order (top-level calls, nested script calls in script submission order, and `office` `run`/`pack` output paths all claim the file before hooks and permission). A steer that arrives during post-execution hooks (`PostToolUse`, `PostToolUseFailure`, `PermissionDenied`, `PostToolBatch`, phase `post_hook`) skips the hook, keeps the executed result and appends a note saying the hook was skipped. Hook boundaries and pre-execution admission have no 350 ms grace period: a steer takes effect at once, and withdrawing it afterwards does not restore a skipped hook. Waiting before execution is revocable (not-started calls return a cancellation result without running). Later file writes in the batch wait for preceding scripts to finish declaring their targets. Reads can proceed.
- **Interruption policy**: tools declare `Cancel` (read, grep, glob, web, read-only MCP: stop waiting and return an interruption result), `Cooperate` (bash, ssh, code, agent, wait, ask_user_question: yield at a safe boundary while keeping the process or child alive) or `Finish` (edit, write, side-effecting MCP: finish the started operation before returning). A call that has not started is simply withdrawn.
- **Processes**: Bash and SSH share one process lifecycle. A foreground process can be handed to the background by `yield_time_ms` or a steer, keeping the same process group, output capture, sandbox, timeout deadline and resource guard — never re-run and never given a new timeout. Each conversation has 8 background slots; when full, a handoff waits in `capacity` for a free slot and re-requests it (a withdrawn steer cancels the handoff), while starting a new background command is refused. Background output keeps the newest 1 MB in memory and spills the full log to a private file (up to 64 MB); the newest 16 finished commands are kept. A natural exit triggers a runtime change immediately, and stopping a command or `mcp_N` for the user wakes an idle task; `wait_tasks` accepts `shell_N`, subagents and `mcp_N`.
- **MCP tasks**: only a tool whose server sets `readOnlyHint: true` counts as read-only; missing annotations count as writes. Read-only calls can be cancelled: abandoning a request sends `notifications/cancelled`, and a read-only server task sends `tasks/cancel` when abandoned. A long-running write returned as an MCP server task is hosted by the conversation as `mcp_N`: it polls `tasks/get`, keeps its resource guard and is listed in `runtime.tasks`, `/api/runtime/resources` and the desktop activity menu; `wait_tasks` waits for it, and `POST /api/tasks/{id}/processes/{shell_id}/stop` (or the menu) requests cancellation. Acknowledgement leaves the task in `cancelling`. A failed status check shows `unknown` and retries with backoff. The write lease stays in place until the server reports a terminal state. An admitted script write that outlives its caller continues as a managed task without being submitted again.
- **Resources**: access classes are `Concurrent`, `WorkspaceRead` (read-only commands and readers; overlap with each other and file edits), `File` (same file serial, different files parallel), `Workspace` (exclusive for unknown mutations), `Resource` (named resource serial) and `Startup` (shared startup directory). Claims are atomic; the queue is fair among conflicting requests; cancelling a waiter revokes its ticket. A waiter blocked by a background owner gets an explicit conflict error after about one second naming the resource, owner and `shell_id`, with suggestions (`wait_tasks`, `kill_shell`, do independent work) instead of waiting for the command to finish. Each worktree is a workspace of its own; worktrees still share `.git`.
- **Runtime API/SDK**: a task summary carries `runtime.calls` (`phase` is one of `preparing`, `permission`, `resource`, `running`, `finishing`, `capacity`, `waiting`, `post_hook`, plus `elapsed_ms`, `reason`, resource owner/holder/queue state or waiting task ids), `runtime.processes`, `runtime.tasks` (MCP tasks), `runtime.agents` (live subagent runtimes with their `wait`) and `wait` (the highest-priority wait reason, with ties going to the earliest call); `queued` lists unread messages with their delivery mode. Every entry carries its identity (`session`, `task`, `agent`, `agent_type`; a subagent's `task` is its parent task's numeric id). `POST /api/tasks/{id}/messages` accepts `delivery`, `/messages/{message}/withdraw` takes an unread message back, `/processes/{shell_id}/stop` stops a background command or `mcp_N`, and `GET /api/runtime/resources` returns `{entries, tasks}` for the scheduler and all running MCP tasks. The SSE stream also sends live `runtime` and `status` events (with `wait` and `runtime`). The SDK exposes `send(..., delivery)`, `withdraw`, `stopProcess`, `resources()`, `cancel`, `RuntimeIdentity`/`RuntimeSnapshot`/`RuntimeWait`/`RuntimeMcpTask`/`RuntimeAgent`/`RuntimeResources`/`Delivery`; the desktop app's activity menu (including MCP tasks) and wait reasons are driven by this snapshot.
- **Known limits**: unknown mutating commands still hold the workspace and may conflict with later edits (now reported quickly); already-started external writes (MCP, remote SSH) may still need to finish; `tasks/cancel` is cooperative; dynamic script targets can delay later file writes; background capacity can require stopping a process; model requests stay serial per session; one turn still produces a complete result for every tool call (tools may return a handle or interruption result early).

## Large outputs

A direct `read` previews 120 lines or about 12 kB by default. Set `offset` and `limit` for a specific range. An explicit limit allows up to about 256 kB. Inside a script, `tools.read` defaults to 2000 lines with the same 256 kB cap. Output too large to return whole (over 12,000 bytes from `bash` per stream, `grep`, `glob` or `code`, 30,000 from `lsp`, 100,000 from an MCP tool, a subagent's report over its limit) is not just cut off: the model gets its first two thirds and its last third, so the end of a build or a test run is still there, with a note between them naming a file that holds all of it (`$TMPDIR/harness-<uid>/tool-output/`, readable by you only, up to 64 MB each, removed after a week). The model can then `read` or `grep` that file for the part it needs. `bash` writes the file while the command runs, keeping only the start and end in memory; stdout and stderr each get their own.

## Web pages

`web_fetch` reads a public web page for the model (documentation, an issue, what an error means), as Claude Code's `WebFetch` does, though it returns the page itself rather than a small model's answer about it. HTML becomes Markdown with the page's title first, leaving out scripts, styles, images, navigation and footers; other text (JSON, plain text, XML) comes as it is, and anything else (an image, a PDF) is refused. Text is decoded in the charset the response or the page names (GBK, Shift_JIS, …), UTF-8 if none. An `http` URL is fetched over `https`. A redirect on the same site is followed, up to 5; one to another host is not, and the model is told where it goes, to fetch that if it wants. A page over 40,000 bytes comes back as its start and end with the whole in a file, as [large outputs](#large-outputs) do; one over 10 MB is cut off. Requests time out after 30 seconds.

- It fetches public addresses only: not `localhost`, names without a dot, `.local` names or loopback, private, link-local and shared (100.64/10) addresses, nor a public name that resolves to one, checked before each request and each redirect. That keeps the model from reaching the desktop API server or another service on your machine or network through it, with two limits: the connection looks the name up again, so a name that changes its answer in between gets through, and behind a proxy that resolves names itself (a TUN proxy's fake-IP DNS, which answers 198.18.x.x for every name) the real address is not seen here.
- It changes no file, but a URL can carry data out, so it is not a read-only tool: in `default` mode it asks, read-only subagents do not get it, and plan mode asks for it too (it is research) rather than refuse it. Rules name domains, as in Claude Code: `WebFetch(domain:docs.rs)`, `WebFetch(domain:*.github.com)`; allowing it for the session suggests the page's domain.
- With the [sandbox](#sandbox) on and `network` off, it refuses to fetch, as commands could not either.

`deepseek_search` and `deepseek_fetch` use DeepSeek's native Search & Fetch API instead: search returns structured results, and fetch returns DeepSeek's extracted page content. Both are shared built-ins in the CLI and desktop tool registry; they do not replace `web_fetch`. The system prompt tells the model to search with `deepseek_search`, read a known URL with `web_fetch` (or `deepseek_fetch` when it fails), and use Chrome for pages that need the user's sign-in or interaction. Their key is its own setting, apart from the model's providers: `"deepseek": { "api_key": "…" }` in the settings file — the desktop app edits it under 设置 → DeepSeek — which may hold a `${VAR}` reference, or `DEEPSEEK_API_KEY` in the environment, the settings winning. In particular, do not put the secret in a shell command the model can see; neither way reaches it. The tools time out after 45 seconds and respect the sandbox's network setting.

## Chrome

`harness --chrome` (or `"chrome": true` in the settings; `--no-chrome` leaves them out for one run) gives the model the `chrome_*` tools, which work in your own Chrome through an extension, the way Claude in Chrome does. A browser started for automation (a debugging port, Puppeteer, `chrome-devtools-mcp`) has a new profile without your sign-ins, automation flags and `navigator.webdriver`, and many sites turn it away or keep asking it to prove it is human; since Chrome 136 a debugging port cannot be opened on your default profile at all. Through the extension the model uses the browser you already run: your profile, sign-ins, fingerprint and network.

```sh
harness chrome install      # write the extension, register this harness as its native host
harness chrome status       # what is installed, and whether a browser is connected
harness chrome uninstall
```

`install` writes the extension to `~/harness-extension` and registers the native messaging host with the Chromium browsers it finds (Chrome and its Beta, Dev and Canary channels, Chromium, Edge, Brave, Vivaldi, Arc; macOS and Linux). Then, once per browser: open `chrome://extensions`, turn on "Developer mode", click "Load unpacked" and choose that directory. The extension connects by itself from then on, whenever the browser runs. Run `install` again after moving the `harness` binary, and after an upgrade when `status` says the extension is not this harness's version (then click the extension's reload button).

Each extension installation has a stable instance id (see it with `/chrome`). A conversation automatically pins its first call when exactly one compatible instance is connected. If several are connected, `/chrome` lists them and the first browser action fails safely until you choose one with `/chrome select <instance>`. `/chrome reconnect` reconnects only to that conversation's pin. A lost request is never replayed: a sent action may already have taken effect, so inspect the page before retrying. In the extension popup, explicitly share a regular HTTP(S) tab with a conversation; conversations otherwise see only their own tabs.

| Tool | |
|---|---|
| `chrome_tabs` | the tabs the tools reach, with their ids |
| `chrome_navigate` | open a URL in a tab or a new one (behind the tab you are looking at) and wait for it to load; `back`, `forward`, `reload` |
| `chrome_close_tab` | close one of those tabs |
| `chrome_read_page` | the page as a list of elements with refs (`link "Sign in" [ref_<document>7] href="/login"`): what can be acted on, everything, or the visible text alone; `query` filters (`a\|b` for either), `ref` reads a subtree. What only a click handler makes active (a custom dropdown's options) is marked `clickable`; text drawn with the page's own font from private-use code points (prices some sites scramble) gets a note |
| `chrome_screenshot` | what the tab shows, or a region of the last screenshot enlarged (the answer gives the formula back to the whole screenshot's coordinates) |
| `chrome_computer` | mouse and keyboard, by ref or by screenshot coordinates: clicks, hover, drag, `type`, `key` (`ctrl+a`, `Down Down Enter`), `scroll`, `scroll_to`, `wait` |
| `chrome_form_input` | set a field's value by ref: text, a checkbox, a select's option |
| `chrome_javascript` | run JavaScript in the page and get its value; top-level `await` works and a promise it ends with is awaited, a rejection being an error |
| `chrome_console` | what the page logged, and its uncaught exceptions |

- **Only the "harness" tab group.** The tools reach the tabs in a tab group named `harness` and no others: `chrome_navigate` makes the group with the first tab it opens, and you can drag a tab into it to hand that page over, or out of it to take it back. Only `http` and `https` pages are opened; browser pages (`chrome://…`) and the Web Store stay closed to extensions.
- **How it is wired.** The extension asks Chrome for the native messaging host `com.harness_agent.chrome`, and Chrome starts the `harness` binary for it. That host listens on a Unix socket in `~/.harness/chrome/run/` and passes requests from harness processes to the extension and the answers back, so several conversations and `harness` processes share one browser. A process must first give the token the host wrote next to its socket (both readable by you only), and the [sandbox](#sandbox) hides that directory from the model's commands: they reach the browser only through the tools, with their permission checks.
- **What attaches the debugger.** Reading a page and filling in fields run in the extension's isolated world and need none. Mouse and key events (real ones: `isTrusted`, as a site expects), screenshots, `chrome_javascript` and `chrome_console` go through `chrome.debugger`, attached to that tab when first needed and let go after it was left alone for a minute. Attaching turns on focus emulation, so a tab behind another takes input and draws as if it were in front: the model works in its tabs while you stay on yours. While it is attached Chrome shows its "harness started debugging this browser" bar; "Cancel" there detaches, and the next call that needs the debugger is refused once, telling the model you stopped it. The `Runtime` domain, whose side effects scripts have been able to notice, is on only for the moment `chrome_console` reads the log. Nothing is added to the page's DOM or its own scripts, and the extension exposes no files to pages, so a site cannot probe for it.
- **It is your browser, not an invisible one.** What this takes away is what marks an automated browser. A site that scores behaviour (how fast and how regularly things are clicked) can still challenge you, and whatever the model does there, it does as you: the system prompt tells it to ask before anything that cannot be undone on your behalf.
- **[Permissions](#permissions).** `chrome_tabs`, `chrome_read_page`, `chrome_screenshot` and `chrome_console` only look, so they run without asking and read-only subagents get them; the others change things: they ask in `default` mode and are refused in plan mode. `chrome_navigate` reaches the network like `web_fetch`, so plan mode asks for it too, and its rules name domains: `chrome_navigate(domain:docs.rs)`, `chrome_navigate(domain:*.github.com)` (allowing it for the session suggests the page's domain). Rules for the other tools name them as they are (`chrome_computer`). With the sandbox on and `network` off, the tools refuse to run, as `web_fetch` does.
- Calls on the same tab run in order; independent tabs may run concurrently. `type` inserts ordinary text in one batch, so use `key` when a page needs individual key events.
- A screenshot is scaled to at most 1568 pixels on its longer side and about 1.15 megapixels (JPEG), what the model sees without it being scaled again; coordinates the model gives are converted back. A tab its window does not show is captured where it is: focus emulation keeps it drawing, and a page that stopped drawing is nudged with a tiny screencast; only where that fails is it brought to the front for the capture, and the tab you had in front put back.
- A page longer than 50,000 bytes comes back as its start and end with the whole in a file, as [large outputs](#large-outputs) do, so the model can `grep` it for an element.
- A dialog the page opens (`alert`, `confirm`, `prompt`, leaving a page with unsaved changes) is accepted while the debugger is attached, and the next result says so; otherwise it waits for you in the tab, and the call times out saying a dialog may be open.
- Not there: reading frames from another site (same-site frames and open shadow trees are read), file uploads, the network log (`performance.getEntriesByType("resource")` through `chrome_javascript` gives most of it), recording, and Windows.

## Code mode

The model has a `code` tool too, unless the settings say `"code_mode": false`: it writes JavaScript that calls its other tools as async functions, so a chain or fan-out of calls takes one round trip, and only what the script prints and its last value come back to the model rather than every tool result.

```js
const files = await tools.grep({pattern: "oldName", path: "src"});
await Promise.all(files.map(path => tools.edit({path, old_string: "oldName", new_string: "newName", replace_all: true})));
({files, check: $`cargo check`.nothrow()})
```

**Which tools the model sees.** Commands (`bash`, `bash_output`, `kill_shell`), file changes (`edit`, `write`) and the tools that ask the user or load a skill are offered both directly and in scripts. The tools for [subagents](#subagents) and `wait_tasks` are offered directly only. `read`, `grep`, `glob` and the rest are offered through `code` only, except to an agent without `bash`, which has the first three directly too. The list does not change when a script fails: other tool definitions would lose the prompt cache of the whole conversation.

**What a script has.**

- `tools.name(input)` takes the input of a direct call. The `code` tool's description gives the TypeScript signature of each tool that is not offered directly, with what it returns; `ALL_TOOLS` lists `{name, signature, description, input_schema}` for all of them, for when there are too many MCP tools to describe.
- ``$`git log -n ${count} -- ${path}` `` runs a command through `bash`. Each value becomes one quoted argument (an array several), so it cannot change the command. It resolves to `{stdout, stderr, exitCode, ok}` and throws on a nonzero exit unless `.nothrow()` is added; `.text()`, `.lines()`, `.json()` and `.timeout(ms)` work as well. A call that was denied or timed out always throws.
- `search(pattern, path, context, limit)`, `view(path, offset, limit)`, `views([...])` and `glob(pattern, path, limit)` are short forms of the lookups. `views` gives an array, with the error of a file it could not read in its place.
- `glob` gives an array of paths, `grep` an array of paths, an object of counts (`count`) or the lines as text (`content`), `tools.bash` the output (`""` when there is none), and an MCP tool its structured content if it has any. When a listing is cut short (1,000 paths and 500 lines by default), the model is told so whatever the script prints. If a hook changed the output, the script gets the hook's text.
- `print` / `console.log` add to the result, and the last expression's value ends it, with the promises in it awaited. Text of several lines is shown as it is rather than as escaped JSON.
- `setTimeout`, `clearTimeout` and `sleep(ms)`. There are no Node or browser APIs, file system or network.

**How it runs.**

- Scripts run in a QuickJS interpreter built into the harness, one persistent context per conversation (and per subagent), on a thread of its own, with 256 MB of memory at most. Top-level variables and functions stay for the next script: `let` and `const` become `var`, so a name can be declared again. A script that `return`s, or declares a `class` again, runs in a scope of its own and leaves nothing behind. `/clear` and `/resume` start a new context. Scripts run one at a time, in the order they were called.
- Every call a script makes runs as the model's own would: input normalized, PreToolUse hooks, [permissions](#permissions) (an ask rule still asks), the workspace and file guards, `/rewind` checkpoints, PostToolUse hooks. The REPL and the desktop app show each one as they show a direct call; the `description` the model gives labels the `code` call, which itself needs no permission. A hook that stops the turn stops the script and then the turn. The calls are not in the conversation's history, so a resumed conversation shows only the `code` call.
- A subagent's `code` calls only the tools that subagent has, and a read-only subagent gets it only as a read-only tool.
- A script that fails says which of its changes had already succeeded, so that they are not made twice. A syntax error shows the line it is on.
- Tool output reaches the script whole (up to 8 MB), not shortened as [large outputs](#large-outputs) are for the model. The script's own result is shortened past 36,000 bytes. Directory instructions found by nested reads accompany even a filtered result. Images and PDF documents its calls return come back with that result, 8 images and 4 PDFs at most; the result says how many more there were.
- `timeout_ms` (default 120000, at most 600000) bounds the script's own execution and its timers, not the time it waits for tool calls. A script that ends while calls it started are still running does not cancel them; their results come back with the script's output.

## Compaction

Compaction takes two steps. To generate a summary, harness reuses the last successful request’s system prompt, ordered tool definitions, reasoning effort along with the conversation key and history to summarize, and appends the summary instruction as one more message. Memories saved since, reloaded tools or settings, the end of a browser turn and the desktop unloading a finished task leave that prefix as it was. Manual `/compact [focus]`, automatic compaction and `/btw` all work this way. Switching models invalidates the snapshot. If the model writes no usable summary (it calls a tool, or runs out of output), it is asked once more on the same prefix. With nothing new since the last compaction, `/compact` sends no request. On resume without a live snapshot, the current tools and permissions determine the request. Cache reuse also depends on routing and expiry.

Automatic compaction starts when estimated input reaches the context window less `max_tokens` and a 5% margin, with a minimum threshold of half the window. With 64k output tokens reserved, this is about 179k for a 256k window or 886k for 1M. Tools still run. A new successful plain text result of at least 2 KiB from `read`, `grep`, `glob`, `code` or `bash` may refer to identical text or a numbered excerpt in the previous 32 messages. Approaching the threshold never rewrites earlier results.

DeepSeek can also compact early after at least 12 messages. It waits until a main request has used 160,000 input tokens, or 240,000 if at least 80% of that input came from the cache. This leaves a fast growing prefix intact for longer. A failure or a hook’s veto stops further early attempts that turn. Manual compaction and the window limit take precedence.

If the gateway reports overflow before the estimate reaches the threshold, harness tries to compact existing history and resend once. Only after the summary request itself overflows does it shorten large successful outputs on a disposable copy, starting at the end to preserve the longest possible prefix. If still necessary, it can omit the oldest exchanges while keeping tool calls with their results. It retries up to four times. A failed or interrupted summary leaves the history intact. When a summary fails at the threshold, the turn goes on once with the full history, and a second failure ends it. A long turn may compact as often as it needs; it stops only after three compactions in a row that each filled up again within 8 messages. If the system prompt, tools and new message alone do not fit, it fails without paying for a summary.

The new context contains the summary, tool counts, the names of loaded skills and the current todo list, plus the user's messages (up to about 20,000 tokens), recent files (up to 20,000 bytes each, about 10% of the window in total, at most about 16,000 tokens for DeepSeek) and quotes of visible replies and plain text tool results from the last six messages (up to about 3,000 tokens, without hidden reasoning or attachments). Those last three share one budget: at most half of the free space, and normally half of the history replaced, so files don't make a short conversation larger. A single long message keeps its start and end. Compacting in the middle of a turn also keeps the images of the current prompt (up to 4), tells the model about plan mode again and has it carry on. Read tracking survives compaction even for files left out of the prompt, and a subdirectory's `AGENTS.md` comes again with the next read there. An unanswered prompt stays intact after the checkpoint. Saved conversations keep the earlier transcript for replay. Only the latest checkpoint and subsequent messages go back to the model.

The desktop and terminal display context sizes, summary duration and reported token usage. The cache hit rate divides cache reads by total input including cached tokens. The trajectory separates summary generation from the first shorter request, which may need to rebuild the cache for the changed history. In `stream-json`, the `usage` events and final totals include summary requests. The `compact` event provides their breakdown. Do not add it to the totals again.

## Resuming conversations

Every REPL and one-shot conversation is saved to `~/.harness/sessions/<id>.jsonl` (readable by its owner only) after each round of tool calls and at the end of each turn, so a crash loses at most the round under way; a conversation saved mid-turn resumes like any other: a header line with the id, working directory, first prompt, model and times, then the history, one message per line. `/clear` starts a new file; the old one stays.

| | |
|---|---|
| `harness -c` / `--continue` | resume the latest conversation from this directory |
| `harness -r` / `--resume` | list this directory's conversations and pick one |
| `harness -r <id>` / `--resume=<id>` | resume that one; a unique prefix of the id is enough |
| `/resume`, `/resume <id>` | the same from inside the REPL |

They combine with one-shot mode: `harness -c "now run the tests"` or `harness -r <id> "..."` (a one-shot `--resume` needs the id). A resumed conversation continues under its id, on the model it last used if that is still configured, and in the REPL its last turns are shown again. Reasoning blocks are kept, so they are sent back to the model that produced them. Resuming resets read tracking. Exact local edits can still use the shortcut above. Desktop tasks are saved the same way: the desktop app lists this directory's saved conversations when you start a task and goes on with one in a new task (on the main agent), showing what it had so far; one already open in a task opens that task.

Ways to copy a conversation: in the CLI, `/fork [id]` (without an id it copies the current conversation, with one a saved conversation) creates a new session and prints its id, leaving the current conversation open; in the desktop app, every saved-session row and the conversation menu have **分叉会话 / Fork** (whole conversation), the final reply of each finished turn has **从此回复后分叉** (keep the conversation up to and including that reply), and `/fork` in the composer copies the whole conversation. These desktop actions open the new idle task right away. The main agent can also copy a conversation with the `fork_session` tool: without `session_id` it forks the current conversation, with only the completed turns before the running one; with a saved session's id or unique prefix it forks that conversation instead (in its working directory; the UI buttons fork into the current working directory). The fork gets its own id and a title ending in `(fork)`, keeps the source's messages and model, starts no turn and leaves the source untouched; resume it with `/resume <id>` or from the desktop app's history list. File rewind checkpoints are not copied; a running task must be idle before the UI can fork it.

## Rewinding

As in Claude Code, every prompt you send in the REPL is a checkpoint: before `edit` or `write` first changes a file after it, the file is kept as it was (or noted as not there yet). `/rewind`, or Esc twice at an empty prompt, lists the conversation's prompts, the most recent first, with how many files each changed. Pick one by its number, see which files going back to before it would change (`+3 -1`, `removed`, `recreated`), and choose what to restore:

| | |
|---|---|
| code and conversation | both of the below |
| conversation | that prompt and everything after it leave the conversation, and the prompt goes back into the input box to edit and send again; the files stay as they are |
| code | every file changed since is put back the way it was before that prompt, and files created since are removed; the conversation stays |

- Only changes made with `edit` and `write`, a subagent's too, are tracked. What `bash` commands, MCP tools or your editor change is not, and restoring the code overwrites what you changed since in the files it puts back: it does not replace version control.
- Messages sent from the input box while a turn runs belong to that turn's prompt; a turn for a background subagent's report makes no checkpoint.
- A compaction removes the earlier checkpoints with the conversation they belong to: only prompts after it can be rewound to.
- Rewinding resets read tracking. Bulk edits and overwrites require fresh reads.
- Checkpoints are saved with the session, the kept versions in `~/.harness/file-history/<id>/` (readable by their owner only), so they still work after `--continue` or `/resume`. A conversation rewound to its first prompt is no longer saved. In the desktop app, `回退…` under a task's `⋯` lists its prompts and goes back to before one, with the code, the conversation or both; the prompt goes back into the message box.

## Permissions

By default the harness runs every tool call without asking, as before; the OS [sandbox](#sandbox) is what contains the model's commands. The `permissions` section of the [settings](#settings), in Claude Code's format, can make it ask first, or refuse:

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

- Rules take Claude Code's permission syntax, as hooks' `if` does: a tool by its name or Claude Code's (`Bash`, `Edit`, `read`), with what its command starts with (`git commit:*`) or what its path matches (`src/**`, as written or relative to the working directory, or to a worktree subagent's worktree, with `.` and `dir/..` taken out, so `Read(.env)` covers `./.env`) in parentheses. `mcp__<server>` is all of that server's tools, and a trailing `*` any tool whose name starts so.
- A compound command (split at `&&`, `||`, `;`, `|`, `|&`, `&` and newlines, outside quotes; redirections such as `2>&1` do not split it) is denied or asked about when any of its commands is, and allowed without asking only when every one of them is allowed, by one rule or another: `Bash(cargo test:*)` allows `cargo test 2>&1` but not `cargo test && make`. A `Bash(…)` pattern never allows a command with a command substitution (`$(…)`, backticks, `<(…)`), a heredoc, a `#` comment or `$'…'` quoting; `Bash` alone allows every command.
- As in Claude Code, rules match each command with and without its wrappers: `timeout`, `time`, `nice`, `nohup`, `stdbuf`, `command`, `builtin`, `noglob` and `xargs` without options, so `Bash(npm test:*)` allows `timeout 30 npm test` and `nice -n 5 npm test`. An allow rule also looks past leading assignments of variables that only change output or logging (`NODE_ENV`, `CI`, `RUST_LOG`, `NO_COLOR`, `LANG`, …), not of others (`PATH=. npm test` asks); a deny or ask rule looks past any assignment, so `Bash(rm:*)` denies `FOO=1 nohup rm -rf x`. Runners such as `npx`, `watch` or `docker exec` are not stripped.
- Commands that only read run without a rule, in every mode but where a deny or ask rule says otherwise, as Claude Code's built-in set does: `ls`, `cat`, `head`, `tail`, `grep`, `wc`, `diff`, `stat`, `du`, `echo`, `pwd`, `cut`, `tr`, `basename`, `dirname`, `realpath`, `which` (`-a`, `-s`), `find` without `-exec`, `-delete`, `-fprint` and the like, `cd` into a directory under the working one, and reading forms of `git` (`status`, `diff`, `log`, `show`, `blame`, `ls-files`, `rev-parse`, …; not `grep`, whose `-O` runs a program; `branch`, `tag`, `remote` and `stash` only listing; no options before the subcommand but `--no-pager`, no `--output` or `--ext-diff`). The list is the harness's own: Claude Code does not publish its whole set. Such a command still asks when it redirects to or from a file (only `/dev/null` and `2>&1`-style redirections are fine), expands something (`$VAR`, `~`), is named by a path or with quotes (`/bin/ls`), names a file a `Read` deny rule covers (any relative path after a `cd`, when there is such a rule), or has an unquoted glob while there is such a rule (`find` and `git` never take one); `git` asks after a `cd` elsewhere in the same command, where it could run another repository's hooks. So `cargo test && git status` needs only `Bash(cargo test:*)`.
- A rule allows the command, not the files it redirects to or from (`> file`, `>> file`, `2> file`, `&> file`, `< file`) or writes with `tee`, as in Claude Code: a rule lets such a command run without asking only when each file is in the working directory or an `Edit` (`Read`, for `<`) allow rule covers it, and is named plainly (no `$VAR`, `~` or glob). `Bash(cargo test:*)` runs `cargo test > out.log` but asks for `cargo test > /tmp/out`; `/dev/null` and `2>&1` are always fine. An `Edit` deny rule refuses a command writing a file it covers that way, and a `Read` deny rule one reading it, in every mode: with `Edit(.env)` denied, `echo x > .env` is refused.
- A deny rule refuses a call in every mode, a PreToolUse hook's `allow` included. Then an ask rule asks, in every mode, a hook's `allow` included, as in Claude Code. Then a hook's `ask` asks and its `allow` lets the call run (in plan mode, only a call that reads: for one that changes things it does nothing). Then an allow rule, or one you allowed for the session, lets it run. Otherwise the mode decides:

| Mode | |
|---|---|
| `bypassPermissions` (default) | everything runs |
| `default` | what only reads runs (`read`, `grep`, `glob`, `lsp`, MCP tools marked read-only, the commands above that only read), and in the sandbox `bash` too (`"auto_allow_bash": false` in the `sandbox` section asks for it as well); the rest asks |
| `acceptEdits` | as `default`, and `edit` and `write` run for files in the working directory |
| `plan` | only what reads runs (commands that only read too); the rest is refused, and the model is told to research and present a plan. Leaving plan mode tells it it may go ahead |

- The tools that start or wait for other work (`agent`, `message_agent`, `stop_agent`, `wait_tasks`, `bash_output`, `kill_shell`) never ask; the calls of the subagents they start do, as subagents share their conversation's permissions and mode. A background subagent's question shows like the main agent's.
- In the REPL a question takes the input box's place: `Allow bash(make)?` with what it needs asking for (an edit's lines too; a command or `code` script whole when the title shows only part of it, and another tool's input (an MCP tool's, say) field by field unless the title holds all of it, up to 12 rows, the rest in the Ctrl+O transcript, which opens while it asks), and 1 to allow it, 2 to allow it and calls like it for the session (`Bash(make:*)`, `Edit`; a rule for each command of a compound one not allowed yet, up to five, and no such choice when rules could not cover the whole command), or the last choice or Esc to refuse it, telling the model to do something else. In the desktop app it shows in the task with buttons, and the whole command or input. A `PermissionRequest` [hook](#hooks) runs first and may decide instead. Where no one can be asked (one-shot mode, redirected input, a forked skill), the call is refused, and the model is told how it could be allowed.
- Shift+Tab, `/permissions` or `--permission-mode MODE` change the mode; a mode other than the starting one shows under the input box. The desktop app sets it per task under `⋯`.

## Sandbox

`harness --sandbox` (or `HARNESS_SANDBOX=1`, or `"enabled": true` in the settings' `sandbox` section) runs the model's `bash` commands and `grep` / `glob` searches in an OS sandbox: Seatbelt (`sandbox-exec`, built in) on macOS, [bubblewrap](https://github.com/containers/bubblewrap) on Linux (`apt install bubblewrap` / `dnf install bubblewrap`; it needs unprivileged user namespaces, which some containers lack). `--no-sandbox` or `HARNESS_SANDBOX=0` turns it off for one run. If the sandbox cannot start, the harness exits rather than run without it.

- **Reads**: everything except `deny_read`, `~/.harness/chrome/run` (the sockets through which the [Chrome](#chrome) tools reach your browser), and `~/.harness/worktree-owners` (the ownership records of worktrees).
- **Writes**: only the working directory, the temp directories (`/tmp`, `/var/tmp`, `$TMPDIR`, and on macOS the per-user temp and cache directories), `allow_write`, and the worktrees root (default `~/.harness/worktrees`) where the main agent manages worktrees. A subagent in one worktree gets narrower rules: it may write its own worktree and the shared git metadata it needs to commit (not the main index/HEAD, config or hooks) but not the main checkout or another worktree. In the working directory, `.harness/`, `.claude/`, `.mcp.json` and, in a git repository, `.git/hooks/`, `.git/config`, `.git/config.worktree` and `.git/commondir` (which names the repository whose config git reads) stay read-only, because they make code run outside the sandbox later (MCP servers, hooks, `core.fsmonitor`); so do `commondir` and `config.worktree` in each linked worktree's `.git/worktrees/<id>/`. `.git` and those worktree directories cannot be renamed or removed (so `git worktree remove` runs outside the sandbox). On Linux, where bwrap mounts a stand-in over a protected path that does not exist yet, the stand-in for a missing `.git/commondir` is a file holding `.` (git then reads `.git` as before; an empty one would stop it), made by the harness while sandboxed commands run and removed after: meanwhile `git rev-parse --git-common-dir` prints an absolute path, and a harness that is killed leaves the file until its next sandboxed command.
- **Network**: loopback only (local servers and tests work; DNS and outbound connections fail), unless `"network": true`.
- Commands run in a new session without a terminal. On Linux they also get their own PID namespace, so background jobs end with the command; on macOS, setuid programs (`sudo`, `ps`) cannot run.

The `read`, `edit`, `write` and `lsp` tools check the same rules. `/sandbox` shows them, the REPL banner says `sandboxed`, and the system prompt tells the model the limits, so it reports a blocked action instead of working around it. MCP and language servers, [hooks](#hooks) and the harness itself are not sandboxed.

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

Paths take `~/` and `${VAR}`; relative ones are relative to the working directory. Where rules overlap the deeper path wins, so `"deny_read": ["~"]` hides the home directory while a working directory inside it stays usable. The config comes only from your settings file, so a repository cannot switch the sandbox off. When git's metadata is outside the working directory (a subdirectory of the repository, without a worktree), commits need its path in `allow_write`; a worktree session's shared metadata is allowed automatically. On Linux, a protected path that does not exist yet is covered by an empty stand-in while commands run, removed once none is running.

## MCP servers

Declare servers under `mcpServers` in the [settings](#settings), in the same shape as Claude Code's `.mcp.json`. A project's `.mcp.json` is not read; copy the servers you want into your settings.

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

- Transports: `stdio` (default when `command` is set) and streamable `http` (default when `url` is set), via the official Rust SDK [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk). A stdio server may set `cwd`, the directory it runs in.
- For remote OAuth, run `harness mcp login NAME` and open the printed URL. The PKCE callback listens on loopback. Private grants in `~/.harness/oauth/` refresh automatically. Use `harness mcp status NAME` or `harness mcp logout NAME` to inspect or remove the local login. Plugin server names use `plugin:PLUGIN:SERVER`.
- Server configuration supports `oauth`, `oauth_resource`, `scopes`, `headersHelper`, `enabled_tools`, `disabled_tools` and per-tool approval modes. Missing environment variables are reported. Rules and hooks can use the full name of a shortened tool.
- `${VAR}` / `${VAR:-default}` are expanded from the environment in every string.
- Servers connect concurrently at startup, in the background: the REPL is ready at once (the banner says how many are connecting), and its first request waits for them, so a conversation has the same tools, and the prompt cache the same prefix, from the start. One-shot mode and the desktop app wait before starting. A server that fails is reported and skipped; `/mcp` shows how long each took.
- A connection that is lost (the server exited, or an HTTP session expired) is opened again on the next call, with the tools as first listed. A call the loss cut short is repeated only if the tool is read-only (`readOnlyHint`); otherwise the model is told it may already have taken effect. After a failed reconnect, calls fail at once for 10 seconds before it is tried again.
- `/reload-plugins` keeps the plugins' servers whose config did not change running, rather than starting them again.
- Tools are exposed as `mcp__<server>__<tool>`. A name over the API's 64 characters is shortened from the server's end and ends in a hash of the whole, so a server's tools keep apart. Text, embedded text resources and PNG/JPEG/GIF/WebP images are passed back to the model.
- A stdio server's stderr goes to `$TMPDIR/harness-mcp-<server>.log`.
- `"alwaysLoad": true` keeps a server's tools loaded even when the others are [deferred](#deferred-tools).

### Deferred tools

Many MCP tools can take much of the context before any work starts. Once their definitions would take a tenth of the context window, and the provider has `tool_search` on, a conversation defers them, as Claude Code does: they are sent with `defer_loading`, so the API leaves their descriptions and schemas out of the context, and the model is told only their names, in a `<deferred-tools>` message. It loads the ones it needs with the `tool_search` tool (`ToolSearch` to hooks): by name (`select:mcp__gh__create_issue,mcp__gh__list_issues`), by prefix (`mcp__gh`), or by keywords (`github issue`, `+slack send` to require `slack` in the name). The search runs locally, and its result is `tool_reference` blocks, which the API replaces with the full definitions; the tool list never changes, so the prompt cache keeps its prefix.

- The conversation decides once, before its first request, and keeps to it until `/clear`; a resumed or forked conversation that deferred tools goes on doing so. Subagents decide for their own tools.
- The model is told again when the deferred tools change and after a compaction, with the tools it had loaded, to load again.
- Without `defer_loading` (an OpenAI provider, or after a provider refused it), every tool is sent in full and what `tool_search` loaded is told as text, so a conversation carries on across `/model` switches.

## Hooks

Hooks run your own commands at points of the agent loop: to block dangerous commands, format files after an edit, add context to a prompt, or keep the model working until the tests pass. They follow [Claude Code's hook format](https://code.claude.com/docs/en/hooks), which Codex shares, so scripts written for those work here. Declare them under `hooks` in the [settings](#settings):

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

| Event | Runs | Matcher | What it can do |
|---|---|---|---|
| `PreToolUse` | before a tool call | tool name | block the call (exit 2, or `permissionDecision: "deny"`), change its input (`updatedInput`), add context |
| `PostToolUse` | after a call that succeeded | tool name | give the model feedback (exit 2, or `decision: "block"` with a `reason`), add context, replace the result (`updatedToolOutput`) |
| `PostToolUseFailure` | after a call that failed | tool name | give the model feedback, add context |
| `UserPromptSubmit` | before your prompt is sent; a `/command` comes as you typed it, before it is expanded | — | refuse it (exit 2 or `decision: "block"`; the reason is shown to you), add context |
| `Stop` | when the model ends its turn | — | send it back to work (exit 2 or `decision: "block"`; the reason is its instruction) |
| `SubagentStart` | before a subagent's first request | agent type | add context for the subagent |
| `SubagentStop` | when a subagent ends its run | agent type | the same as `Stop`, for the subagent |
| `PreCompact` | before the conversation is [compacted](#compaction) | `manual` (`/compact`), `auto` | keep it from being compacted (exit 2 or `decision: "block"`); an automatic compaction is then skipped and the request goes as it is, which may overflow the context |
| `PostCompact` | after it was compacted | `manual`, `auto` | nothing; it gets the summary |
| `SessionStart` | before the first request of a conversation, and after `/clear`, `/resume` or a compaction | `startup`, `clear`, `resume`, `compact` | add context |
| `SessionEnd` | when a conversation that sent a request ends: before `/clear` or `/resume` replaces it, when you quit the REPL, at the end of a one-shot run, when its desktop task is deleted | `clear`, `resume`, `prompt_input_exit`, `other` | nothing; it gets 1.5 s unless it sets `timeout` (at most 60 s) |
| `Notification` | when the REPL's prompt, or a desktop task, has waited 60 s for you after a turn | `idle_prompt` | nothing; it gets `notification_type` and `message`, e.g. to show a desktop notification |
| `PermissionRequest` | before you are asked about a tool call (see [Permissions](#permissions)) | tool name | decide instead of you: `hookSpecificOutput.decision.behavior` `"allow"` or `"deny"` (with a `message` for the model); it gets `permission_suggestions` too |

- A hook runs as `sh -c <command>` in the working directory (a worktree subagent's worktree, which its input's `cwd` names too), outside the sandbox, with `$CLAUDE_PROJECT_DIR` and `$HARNESS_PROJECT_DIR` set to the directory the harness started in. With `args` (a list of strings), `command` is started directly with them instead, without a shell, so nothing in them is expanded or split (a plugin's `${CLAUDE_PLUGIN_ROOT}` and the like are still replaced). It gets the event as JSON on stdin: `session_id`, `transcript_path` (the saved session file), `cwd`, `hook_event_name`, `model`, `permission_mode` (the conversation's [permission mode](#permissions)), `agent_id` and `agent_type` in a subagent, and the event's own fields (`tool_name`, `tool_use_id`, `tool_input`, `tool_response` or `error`; `prompt`; `stop_hook_active`, `last_assistant_message`; `trigger`, `custom_instructions`, `compact_summary`; `source`, `reason`).
- Exit code 0: stdout is read as JSON if it starts with `{` (`continue` / `stopReason`, `systemMessage`, `decision` / `reason`, `hookSpecificOutput`), otherwise it is context for the model for `SessionStart`, `SubagentStart` and `UserPromptSubmit`, and ignored for the rest. Exit code 2 blocks, with stderr as the reason. Another exit code, a timeout (`timeout`, in seconds, default 600), a command that cannot start or bad JSON is shown to you and changes nothing, unless the command hook sets `"onFailure": "block"`: then a failure blocks as exit code 2 would, for a guard that must not be skipped when it breaks. `continue: false` ends the turn.
- Tools also match, and appear to hooks, under their Claude Code names: `bash` is `Bash`, `read` / `edit` / `write` / `grep` / `glob` / `lsp` are `Read` / `Edit` / `Write` / `Grep` / `Glob` / `LSP`, `web_fetch` is `WebFetch`, `deepseek_search` is `WebSearch`, `agent` is `Agent` (or `Task`); MCP tools keep `mcp__<server>__<tool>`. A matcher made of names (`Edit|Write`) matches them exactly, anything else is a regular expression (`mcp__fs__.*`), and an empty one or `*` matches everything. The file tools' `path` also comes as `file_path`, and an `updatedInput` may use either.
- `permissionDecision: "ask"` makes the call ask the user (see [Permissions](#permissions)), and `"allow"` lets it run without asking, unless a deny rule refuses it or an ask rule asks; in plan mode it does nothing for a call that changes things.
- A `prompt` hook (`{"type": "prompt", "prompt": "…", "model": "…", "timeout": 30}`) asks a model instead of running a command: the conversation's, or `model` when it names one the providers know (Claude Code's `haiku` and the like do not). The event's input JSON goes in place of `$ARGUMENTS` in the prompt (after it, without one), and the model answers `{"ok": true}` or `{"ok": false, "reason": "…"}`; `ok: false` acts like exit code 2 with the reason, so a Stop prompt hook sends the model back to work. It gets 30 s unless it sets `timeout`; its requests are not counted in `/usage`.
- All the hooks matching an event run at once, at most 12 at a time; a command listed twice runs once. Hooks run in subagents too (`SubagentStop` instead of `Stop`) and in desktop tasks.
- What hooks tell the model arrives in `<hook-feedback>` blocks; what they have for you (a `systemMessage`, a refusal, a failure) shows as a `⚑` line.
- `if` narrows a hook of a tool event to some calls, in Claude Code's permission syntax: `Bash(git commit:*)` or `Bash(git push *)` (the command, or a part of a compound one, starts so, with or without the wrappers and assignments permission rules look past; `*` matches anything), `Edit(src/**/*.ts)` (the file path), or a tool's name alone. A hook with `async: true` runs in the background without holding up the call; what it has for the model goes with the next request. With `asyncRewake: true` it does too, and if it exits with code 2 the model is woken with its `rewakeMessage` and the hook's reason, in a turn of its own if it is idle.
- `SessionStart` runs before the first `UserPromptSubmit`. Additional events include `UserPromptExpansion`, `PreSkillShellCommand`, `PostToolBatch`, `PermissionDenied`, `StopFailure`, `Interrupt`, `PreModelRequest` and `PostModelRequest`. Request diagnostics run per attempt. `Skill` input includes `skill` and `args`.
- Hooks also accept `http` (HTTPS or loopback HTTP), `mcp_tool` and `agent` (a reviewer limited to read, grep and glob). Only explicitly listed `allowedEnvVars` expand in HTTP headers. Command hooks support `shell`, `once`, `statusMessage` and `rewakeSummary`. Session start commands can append literal `export KEY=value` lines to `$CLAUDE_ENV_FILE`. Cursor plugins can use flat `hooks-cursor.json` entries.

## Project notes

If the working directory has an `AGENTS.md`, its contents go into the system prompt, for the main agent and for subagents (except the built-in `explore`, which only searches). Past 40,000 bytes it is cut at a line, and the model is told to read the rest. Two more are read:

- `~/.harness/AGENTS.md`, your own instructions for every project, goes into the system prompt too, before the project's (cut at 20,000 bytes).
- An `AGENTS.md` in a subdirectory of the working directory (`crates/core/AGENTS.md`) comes with the first file the model `read`s below it, after the file's lines, outermost first, each once (cut at 20,000 bytes). After a [compaction](#compaction) they come again, as the model no longer has them.

No other file (a `CLAUDE.md`, one in a parent directory) is looked for.

In a git repository, the first message of a conversation (the REPL's first one, after `/clear`, each new desktop task; not a subagent's) also carries a snapshot of it, as Claude Code's does: the branch, the main branch (`origin/HEAD`), `git status --short` (up to 40 lines) and the last 5 commits, marked as taken when the conversation started. It goes in the message rather than the system prompt, whose cached prefix other conversations in the project share. Git runs for it without taking the index lock and without an fsmonitor program; the transcript and saved-session lists leave it out. `"git_status": false` in the settings turns it off.

harness reads project notes at the start of a conversation, after `/clear` or `/resume`, and for each new desktop task. `/init` asks the model to create or tighten `AGENTS.md`, aiming for fewer than 40 short lines of verified commands and project-specific constraints. It consults the code, README and other agent notes (Claude Code, Cursor, Copilot) and leaves those files alone. Use `/init <notes>` to specify additional topics. This also works one-shot (`harness /init`) and in the desktop app.

## Memory

What should outlast a conversation is kept as Markdown files, one fact each, which you can read, edit and delete at any time:

- `~/.harness/memory/user/`: about you and how you like to work, for every project
- `~/.harness/memory/<repository>-<hash>/`: about one repository, shared by its worktrees and subdirectories (outside git, about the directory)

```markdown
---
name: Fork entry point
description: Where the fork button belongs; read before changing message actions.
type: feedback
---

Fork from the end of a reply, not from below the prompt: ...
```

A conversation starts with note names, descriptions and excerpts, about 4 KB each for global and repository notes, and the model reads one in full with `memory_read` when it matters. The list stays as it was until the next conversation, so saving something does not cost the prompt cache. A file without the frontmatter works too: its first line describes it.

The model saves with `memory_save` when you ask it to remember something, correct how it works, or state a lasting preference or decision. It is told to leave out what the code, git history or `AGENTS.md` shows, the state of the current task, and secrets; text in the form of a key or password is refused. Saving does not ask, deleting (`memory_delete`) does, and both show the previous text in the conversation; `permissions` rules apply to both. Subagents get no memory tools.

See and change memories with `/memory`, under **记忆** in the desktop settings, or in the files. `/memory tidy` (**让 Harness 整理**) has the model look for outdated, repeated and needless ones and propose changes before making any. `"memory": false`, `/memory off` or the switch in the settings turns memory off for new conversations, together with the history search of the desktop's projects. `--bare` leaves it out too.

### Automatic learning

The desktop checks every 30 seconds for new memory-enabled root sessions idle for two minutes. By default it sends visible conversation excerpts to the default model, which may differ from the original session model. It extracts task accounts and combines the latest 16 into a project digest. Credential filtering is best effort. Memory settings let you pause learning (`memory_learning`), select a separate `memory_model`, or change `memory_daily_limit` (24 logical requests per UTC day across workspaces). The main memory switch also pauses learning.

Generated Markdown lives in `data.db`, scoped by workspace and project ID. New sessions receive the digest or recent excerpts while consolidation is pending. Use `memory_recall` to search or retrieve details by session ID. Reading details extends the 90-day retention period. Archiving, moving, rewriting or deleting a source invalidates the derived account. Settings show the digest and accounts and let you process up to three sessions immediately, including older memory-enabled sessions. Forgetting an account excludes that source from future learning. Original transcripts and existing prompt snapshots remain. The CLI uses explicit notes only.

The desktop imports the notes of earlier versions once, when it opens their workspace. The originals stay in `~/.harness/data.db`.

Rules that must always apply belong in [`AGENTS.md`](#project-notes); memory is for what comes up along the way.

## Skills

A skill is a directory with a `SKILL.md` (the [Agent Skills](https://agentskills.io) format):

```markdown
---
name: release-notes
description: Draft release notes from the git log. Use when asked for a changelog.
---
1. Run `git log --oneline <last-tag>..HEAD` ...
```

Skills are discovered in `.harness/skills/`, `.claude/skills/`, `.agents/skills/` (the location Codex and other agents share), `~/.harness/skills/`, `~/.claude/skills/` and `~/.agents/skills/` (earlier wins on name clashes), and come with [plugins](#plugins). Only each skill's name and description (cut to 300 characters) go to the model up front, listed in the `skill` tool; the body is loaded when the model calls that tool or when you type `/<name>`. Bundled scripts and reference files are used through the normal tools, relative to the skill's base directory, which the loaded skill states.

As in Claude Code:

- `$ARGUMENTS` in the body is replaced by the arguments, `$ARGUMENTS[N]` or `$N` by the Nth (from 0, split like a shell would), and `$name` by the one at the position of `name` in the frontmatter's `arguments` list; `\$` keeps a `$`. Arguments no placeholder took are appended as `ARGUMENTS: …`. `${CLAUDE_SKILL_DIR}` and `${CLAUDE_PROJECT_DIR}` are replaced by the skill's and the working directory.
- Skill shell commands use permission checks for both user and model invocations. Shell arguments are quoted. Both `PermissionRequest` and `PreSkillShellCommand` can intervene.
- YAML supports `when_to_use`, `paths`, `shell`, `hooks`, `effort`, `allowed-tools` and `disallowed-tools`. Grants last for the turn. Direct invocations can switch `model` for that turn. Templates support `${CLAUDE_SESSION_ID}`, `${CLAUDE_EFFORT}` and file mentions. Nested skills and `agents/openai.yaml` with `policy.allow_implicit_invocation: false` are recognized.
- `disable-model-invocation: true` keeps the model from loading a skill (only `/<name>` runs it); `user-invocable: false` keeps it out of the `/` commands.
- `context: fork` runs the skill in a [subagent](#subagents) of its own: loading it starts one with the skill's text as its prompt, and only its report comes back (for `/<name>`, the report goes to the model, which takes it from there). `agent` picks the subagent type (default `general-purpose`), `model` its model (`<provider>/<model>`; `sonnet`, `opus`, `haiku` and `inherit` mean the default), and `allowed-tools` (`Read, Grep, Bash(git status:*)`; what is in parentheses is ignored) leaves it only those of its agent's tools. A subagent, which starts no subagents, loads such a skill in place instead.

Claude Code's commands, the older form of a skill, work too: each Markdown file in `.harness/commands/`, `.claude/commands/` or the same under `~` (earlier wins) runs as `/<file name>`, and a subdirectory adds a part (`frontend/component.md` is `/frontend:component`). They take the same frontmatter (`description`, else their first line describes them) and placeholders, and the model can load them through the `skill` tool unless `disable-model-invocation` is set. A skill wins over a command of the same name.

## Subagents

Use `harness --agent NAME` or choose an agent in the desktop app. Definitions can set `maxTurns`, `background`, `color`, `skills` (preloaded as instructions), and `memory` (`user`, `project` or `local` under `.harness`). A custom main agent can prepend `initialPrompt`. Plugin agents ignore it. Claude model names inherit the configured model unless qualified with a provider. A cancelled stream keeps the visible partial reply.


The main agent can hand a task to a subagent with the `agent` tool. A subagent works in a conversation of its own, with its own system prompt and tool set, and only its final report comes back, which keeps long searches out of the main context. Several subagents started in one response run in parallel. `agent`, `message_agent`, `stop_agent` and `wait_tasks` are called directly only, not from [`code`](#code-mode) scripts, so a script's timeout or failure cannot lose a report.

- **`explore`** (built-in): finds things out in local files without changing them. Its tools are `grep`, `glob`, `read` and read-only `code`.
- The `agent` call can pick the subagent's `model` (any `<provider>/<model>` or bare name listed on the provider) and `effort`; the call's choice wins over the agent definition's, then `subagent_model`. `fork` always inherits the conversation's model.
- **`general-purpose`** (built-in): a coding agent with the main agent's tools (`bash`, `edit`, `write`, MCP tools and the rest, under the same sandbox) for multi-step research or a well-scoped change. Subagents share the working directory, so the main agent is told to give each one that changes files its own files.
- **`fork`** (built-in): a copy of the main agent that starts with its whole conversation, the same system prompt, tools and model, for a side task that needs what the conversation already knows. As its requests start with the same prefix, they read it from the prompt cache, which makes a fork cheap to start despite the long context. Its first message answers the calls of the response that started it (the call that started it says it is a fork) and then gives it the task. It has the subagent tools in its tool list, to keep the prefix the same, but they refuse to run there.
- **Custom agents**: Markdown files in `.harness/agents/` or `.claude/agents/` (project or `~`; the first found wins, and a file named like a built-in overrides it):

  ```markdown
  ---
  name: reviewer
  description: Reviews the current diff for bugs. Use after making changes.
  tools: read, grep          # optional; `mcp__server__*` matches a prefix
  disallowedTools: write     # optional; tools it never gets, named as in `tools`
  permission: read-only      # default; `write` allows bash/edit/write and non-read-only MCP tools
  model: claude-sonnet-5     # optional
  effort: low                # optional; how hard it thinks (low … max)
  autoCompactWindow: 100000  # optional; compact its conversation as if the window were this big
  isolation: worktree        # optional; run it in a git worktree unless a call says otherwise
  ---
  You are a code reviewer...
  ```

- **Custom agents default to read-only**: a read-only agent only gets tools marked read-only (`read`, `grep`, `glob`, `lsp`, `skill`, and MCP tools whose server sets `readOnlyHint`), even if its `tools` list names others. `tools` narrows further. An agent without `bash` does not get `bash_output` or `kill_shell` either, having no background commands. The `agent` tool lists each type as read-only or able to modify files by the tools it actually gets, with its description cut to 400 characters.
- Subagents cannot start subagents. Their file reads use their own tracker, so they never count as reads for the main agent's `edit` and `write`.
- Model: the `agent` call's `model`, else the agent's `model`, else `subagent_model` / `HARNESS_SUBAGENT_MODEL`, else the model the conversation is on now (after any `/model` or `/effort`); any `<provider>/<model>` or bare model name. A `fork` inherits the conversation's model and rejects `model`. Effort: the `agent` call's `effort`, else the agent's, else the conversation's. Claude Code's `sonnet`, `opus` and `haiku` aliases count as unset, like `inherit`.
- Tools may be named as in Claude Code (`Read`, `Bash`, `KillShell`); they map to the harness's own (`LS` to `glob`). A `name` the harness cannot use (one with a space, as Claude Code allows) gives way to the file's name.
- `/agents` lists the available types.

### Background subagents and follow-ups

- **Foreground** (the default): the `agent` call waits for the report. A message you send meanwhile ends the wait, not the subagent: the main agent reads your message, and the report arrives later. Interrupting the turn stops the subagents it waits for; the main agent hears of it with your next message and can continue them.
- **Background** (`run_in_background: true`): the call returns at once with the subagent's `agent_id`, and the main agent carries on. When the subagent is done, its report goes to the main agent with its next request: during a turn, after the tool calls running then (or, if the model was writing its answer, it carries on instead of ending the turn); after the turn, in a turn of its own. The REPL starts that turn while the prompt is empty. Anything you have typed is kept, and the report goes along with your message instead. One-shot mode waits for background subagents before it exits, showing what each did last, and a desktop task starts the turn when it is idle. Background subagents keep running when you interrupt the turn.
- **Reports**: every report reaches the main agent once, as the result of the call that waits for it or in a later message. A report it did not get before the app quit comes with your next message after the conversation is resumed.
- **Follow-ups**: every subagent keeps its conversation, which is saved with the main one. `message_agent` continues one that finished, failed or was stopped, with its context, model, tools and worktree, also after a restart. One that is working reads the message at its next step. Either way the call waits for the report that follows, or with `run_in_background` returns at once. `stop_agent` stops one; changes it made remain. An `agent_id` is the type and a number, such as `explore-2`.
- `/tasks` lists this conversation's subagents; `/stop <id>` stops one and `/stop` every running one. The main agent hears about subagents you stopped with your next message. In the desktop app each subagent's card has a Stop button.
- Agents running at once (the main agent, its subagents, desktop tasks) change files one at a time: `edit` and `write` refuse a file another changed since this one read it, rather than write over that change (told by its modification time, size and a hash of its contents, since Linux often gives two writes a millisecond apart one time). A file must have been read in full before `write` replaces it: a partial `read` (with `offset` or `limit`, or past the read limits) allows only `edit` of what was shown. `edit` and `write` write through a temporary file in the same directory and a rename, so a reader never sees a file half written; an existing file keeps its permissions, and a symlink stays a symlink.
- **Worktree isolation**: an `agent` call with `isolation: "worktree"`, or an agent definition whose frontmatter says `isolation: worktree` unless the call overrides it, runs the subagent in a git worktree of its own: a new branch `harness/<name>` from the commit checked out now (`worktree.base_ref: "default"` uses `origin/HEAD`, falling back to `HEAD`), checked out under `~/.harness/worktrees` by default (`worktree.root` moves it), in the same subdirectory of the repository. It sees committed files only, not uncommitted changes. It gets the gitignored files matching `worktree.copy` or the repository's `.worktreeinclude`, the main checkout's `worktree.symlink_directories`, then runs the `worktree.setup` commands in its root. It is confined: `edit` and `write` refuse paths in the main checkout or another worktree, `bash` cannot `cd` into them or point `git` at them (the sandbox, when on, also allows writes only to this worktree and the shared git metadata it needs to commit, and keeps the main index/HEAD, config and hooks read-only); a program that itself opens absolute paths is only stopped when the sandbox is on; MCP tools and hooks run outside the sandbox too, so they can still write absolute paths. When a run ends, a worktree it changed nothing in is removed unless the subagent still has background commands running there; a branch with commits of its own is never deleted. A process killed outright leaves its worktrees; the next one that makes a worktree removes those holding nothing, with their branches, and drops the registration and no-commit branch of one whose directory was removed (ownership files live in `~/.harness/worktree-owners`, hidden from the sandbox; git runs in a worktree only while its `.git` still points into the repository, with fsmonitor off, and hooks off when sweeping). Otherwise its report says where the changes are (files, commits, the branch it actually checked out, untracked files) and how to review, merge and remove them, which is up to the main agent; a subagent stopped before it finished leaves its worktree as it is, and the main agent is told where it is. A follow-up with `message_agent` continues in the same worktree; a saved conversation resumes in its starting directory, not back in a worktree automatically. `harness --worktree[=NAME]` starts a session in one; a desktop task can be started in one, and its subagents inherit it. It needs a git repository with a commit; its `lsp` tool starts a language server for the worktree's own root.
- At most 8 subagents of a conversation run at once. `/clear`, `/resume`, deleting a desktop task or quitting stops those running. They are saved with their conversation (in the CLI under `~/.harness/sessions/<id>.subagents/`), at least every 30 seconds while they work, and are there again when it is resumed. One whose conversation an earlier version did not save can be viewed but not continued.

### Session orchestration

In Full tool mode with subagents enabled, the main agent of a desktop task also gets six `session_*` tools for the other conversations (tasks) in the same workspace: `session_create`, `session_list`, `session_send`, `session_wait`, `session_read` and `session_stop`. One conversation can fan work out to others, message a running or idle one (steering its next step or starting a new turn), wait for a turn to end, read its latest reply or last messages, and stop a running turn while keeping the saved conversation. Subagents do not get them.

- **Projects**: every session can belong to a project (`project_id`, set when creating a task with `POST /api/tasks` or changed with `POST /api/sessions/{id}/project`). `session_create` inherits the calling session's project unless it passes `project_id` itself, `session_list` can filter by project or running state, and tool results include each task's `project_id`.
- **Non-blocking**: `session_create` returns the new `session_id` and `task_id` at once; the new session runs in parallel. When its turn finishes, a `<session-notification>` report with its status and latest reply is pushed into the creating session's inbox, which starts a turn for it when it is idle (like a background subagent's report). `session_wait` never blocks: it returns a status snapshot immediately. When the creating session retrieves a finished child's snapshot (`active: false`), it acknowledges that child's pending completion report so the report does not wake it again; a query by another session never consumes the creator's report. Repeated completion reports for the same session replace the pending one instead of queueing duplicates.
- **Projects vs workspaces**: a *workspace* is a folder the desktop is open in (the sidebar's `工作区` list); a *project* is a group of conversations identified by `project_id` (the sidebar's `项目` list and overview). They are different things: one workspace can hold several projects.
- **Coordinator entry**: a project is started from its own `新建项目` entry, not from a regular chat. It creates a coordinator task (`orchestrator: true` in `POST /api/tasks`), which gets only `session_*` tools plus read-only file tools and never edits or runs commands itself: its prompt tells it to dispatch every piece of work with `session_create`, one session per independent task, and the project id is generated for it when none is given. Sessions it dispatches inherit that project. Regular chats keep `session_*` too, for handing an independent thread to a session, and the prompt tells the model when to use a subagent (inside this conversation, ephemeral report) instead of a session (a separate visible conversation).
- **Overview**: `GET /api/sessions/overview` is the project-level view for the desktop sidebar: sessions grouped by `project_id`, each with its `status`, whether it is `waiting_on_user` (a pending permission or question), its `last_text` and `orchestrator` flag, and per-group `running` and `waiting_on_user` counts.

## Plugins

Plugins are in [Claude Code's format](https://code.claude.com/docs/en/plugins-reference): a directory bundling skills, commands, subagents, hooks, MCP and language servers, usually installed from a marketplace (a repository listing plugins in `.claude-plugin/marketplace.json`). [Codex's plugins](https://developers.openai.com/codex/plugins/build) load as well (see below). `harness plugin` installs and manages them (`/plugins …` in the REPL does the same):

```sh
harness plugin marketplace add your-org/plugins   # owner/repo, a git URL (#ref for a branch or tag), a directory or a marketplace.json
harness plugin install fmt@team                   # fetch it, enable it, and ask for the settings it needs
harness plugin list --available                   # the installed ones, and what the known marketplaces offer
harness plugin disable fmt@team                   # also: enable, uninstall [--keep-data], configure, update
harness plugin marketplace remove team            # also: marketplace list; add --auto-update
harness --check-plugins                           # load them all, say what loaded and what not, and exit
```

They edit the [settings](#settings), keeping the rest of the file as it is; plugins are enabled there under Claude Code's keys, by `<plugin>@<marketplace>`, which you may also write yourself:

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

- `claude-plugins-official` ([anthropics/claude-plugins-official](https://github.com/anthropics/claude-plugins-official)) and Codex's `openai-curated` ([openai/plugins](https://github.com/openai/plugins)) are known without declaring them, and so is Codex's personal marketplace, `~/.agents/plugins/marketplace.json`, by the name it gives itself. Other marketplaces come from `github` (`repo`, `ref`, `path`), `git` (`url`, `ref`, `path`), `directory` (`path`, read in place, so edits apply at the next start) or `file` (`path` to a `marketplace.json`).
- Marketplaces also support `url`, `settings`, `npm` and Git `sparsePaths`. Plugin sources include local paths, Git, npm, archives and explicitly approved installer commands. Git and npm operations have timeouts.
- Startup uses cached versions under `~/.harness/plugins`. Use `harness plugin install NAME@MARKET`, `harness plugin update` or `/reload-plugins` to fetch missing content. Updates retain versions still in use by running sessions.
- A marketplace with `"autoUpdate": true` (`marketplace add --auto-update`) is fetched again in the background at every start, with its plugins; the new versions apply from the next start, and what happened goes to `~/.harness/plugins/auto-update.log`. Without it, versions move only when you update.
- A plugin's data directory (`${CLAUDE_PLUGIN_DATA}`) is `~/.harness/plugins/data/<id>`; `uninstall` deletes it unless given `--keep-data`.
- `--plugin-dir PATH` accepts a plugin, a directory of plugins or a ZIP. `--plugin-url URL` loads Git or HTTPS ZIP sources. Use `harness plugin validate PATH [--strict]` to check a plugin without starting servers.

Each part of a plugin is named after it, as in Claude Code:

| Part | Where | As |
|---|---|---|
| Skills | `skills/<name>/SKILL.md`, plus the manifest's `skills` directories | `/<plugin>:<name>` and the `skill` tool |
| Commands | `commands/**/*.md`, or what the manifest's `commands` names (files, directories, or a map to a `source` file or `content`) | `/<plugin>:<name>` (a subdirectory adds a part: `/<plugin>:db:migrate`); the model can load them as skills unless `disable-model-invocation` |
| Agents | `agents/**/*.md`, or the manifest's `agents` | `<plugin>:<name>` [subagents](#subagents) |
| Hooks | `hooks/hooks.json` plus the manifest's `hooks` | run with yours (see [Hooks](#hooks)) |
| MCP servers | `.mcp.json` plus the manifest's `mcpServers` | `plugin:<plugin>:<server>`, tools `mcp__plugin_<plugin>_<server>__<tool>` |
| Language servers | `.lsp.json` plus the manifest's `lspServers` | the `lsp` tool (see [Language servers](#language-servers)) |
| Executables | `bin/` | on the `PATH` of the model's commands, after yours; the system prompt names them |

- `.claude-plugin/plugin.json` is optional; without it a marketplace entry stands in for it, and the plugin's name is the directory's. Manifest paths must stay inside the plugin.
- Codex's and Cursor's layouts are found too: catalogs in `.agents/plugins/marketplace.json` or `.cursor-plugin/marketplace.json` (their paths start from the directory holding `.agents/`), `local` sources and `url` sources with a `path`, manifests in `.codex-plugin/plugin.json` or `.cursor-plugin/plugin.json`, and an [Agent Plugins](https://agent-plugins.org) `plugin.json` at the root (skills in `skills/`, MCP servers in `mcp.json`, hooks under `extensions."com.openai"`). Hooks and MCP servers also get Codex's `PLUGIN_ROOT` / `PLUGIN_DATA`. Codex's apps (ChatGPT connectors) are left out, and of its MCP settings `cwd` is kept (inside the plugin) while comments and timeouts are dropped.
- `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}` (or `${PLUGIN_ROOT}` and `${PLUGIN_DATA}`) are replaced in hook commands, MCP and language server configs, and skill, command and agent text; hooks and stdio MCP and language servers also get them as environment variables.
- A plugin's `userConfig` declares settings it needs (`type`: `string`, `number`, `boolean`, `directory` or `file`; `title`, `description`, `default`, `sensitive`). `install` and `configure` ask for them; the answers go under `pluginConfigs` in the settings, except `sensitive` ones, which go to `~/.harness/plugins/secrets.json` (readable only by you). They replace `${user_config.<key>}` in hook commands and MCP and language server configs, and, unless sensitive, in skill, command and agent text, which the model reads; hooks and MCP and language servers get them as `CLAUDE_PLUGIN_OPTION_<KEY>` too. A plugin missing an answer that has no default loads with a warning naming `harness plugin configure`.
- Plugin agents get their `tools` as in Claude Code, where that list is all an agent gets: they may write (`bash`, `edit`, `write`) unless they say `permission: read-only`, and without `tools` they get every tool but the subagent ones. Unlike your [custom agents](#subagents), which stay read-only by default: you enabled the plugin, and its agents were written for these rules. Tools the harness lacks (`TodoWrite`, `NotebookEdit`) are skipped; `WebFetch` is `web_fetch` and `WebSearch` is `deepseek_search`. As plugins' skills, commands and agents name Claude Code's tools (`Task`, `Bash`, `Read`, …), the system prompt (a plugin agent's too) says which tool each name is here and which have no counterpart.
- Plugin MCP bundles (`.mcpb` and `.dxt`) and OAuth are supported. `userConfig` validates types, `multiple`, `options`, `min` and `max`. Duplicate plugin names produce a warning. Dependencies, output styles, monitors, channels, themes, workflows, default plugin settings and ChatGPT connectors remain unsupported.
- `/plugins` (and the desktop app's environment page) lists each plugin with what it adds, what was left out, or why it was not loaded. `harness --check-plugins` (with `--plugin-dir` too, to try a plugin you are writing) loads every enabled plugin without starting a session, starts their MCP servers, checks their language servers' commands, says what loaded, what was left out and why, and exits non-zero if a plugin or a server failed.
- `/reload-plugins` reads the settings again and loads the plugins, skills, commands, agents and hooks anew, with the plugins' MCP servers. A conversation keeps its tools and system prompt (the prompt cache's prefix), so they apply to the next one: at once if the conversation is still empty, else from `/clear` or `/resume` on. Providers, the sandbox and your own MCP servers need a restart, as does the desktop app.
- Plugins run commands (hooks, MCP and language servers, `!` lines in their commands), so only your settings and the command line enable them, never the project.

### Installing a plugin from scratch

A marketplace is a directory (or repository) listing plugins. Make one with a plugin that has a command, a hook and a setting:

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

Then add the marketplace, install the plugin (it asks for `name`), check it, and use it:

```sh
harness plugin marketplace add ~/my-plugins   # added marketplace mine with 1 plugins
harness plugin install hello@mine             # Your name (string) [friend; Enter keeps it]: Ada
harness --check-plugins                       # ✓ hello@mine v1.0.0  1 command, hooks (SessionStart)
harness /hello:greet                          # or /hello:greet in the REPL (after /reload-plugins if it was running)
```

The settings now enable `hello@mine` and hold `"pluginConfigs": {"hello@mine": {"options": {"name": "Ada"}}}`. A marketplace in a git repository is added the same way (`harness plugin marketplace add your-org/plugins`), and is cloned rather than read in place.

### Language servers

A plugin's language servers (Claude Code's `.lsp.json` format) give the model an `lsp` tool:

```json
{ "go": { "command": "gopls", "args": ["serve"], "extensionToLanguage": { ".go": "go" } } }
```

- Each takes `command`, `args`, `env`, `extensionToLanguage`, `initializationOptions` and `settings` (what it gets for `workspace/configuration`); only the `stdio` transport is supported, and Claude Code's timeouts and restart settings are ignored. The command must be installed: `--check-plugins` says if it is not.
- A server starts the first time the tool asks about a file with one of its extensions, in the working directory, and stays up until the harness exits (or `/reload-plugins` replaces it). Its stderr goes to `$TMPDIR/harness-lsp-<server>.log`.
- The tool's operations are `definition`, `implementation`, `references`, `hover`, `symbols` (the file's outline), `workspace_symbols` (by `query`) and `diagnostics` (the errors and warnings in the file as it is on disk; the server is sent the file's new text first). Lines and columns count from 1, as `read` shows them.
- Like MCP servers, language servers run outside the [sandbox](#sandbox); the tool checks the files it names against the sandbox's read rules. It counts as read-only, so read-only subagents get it.

## Layout

- `apps/desktop/`, `apps/web/`, `packages/sdk/` — Electron main process, React renderer and shared HTTP/SSE client; `apps/web/src/runtime.ts` maps runtime phases to wait reasons
- `crates/server/src/storage.rs` — SQLite desktop session backend
- `crates/core/src/runtime/` — per-conversation runtime
  - `mod.rs` — task registration, phases, live snapshot independent of the agent lock, same-file batch dependencies and steer boundary waits
  - `dispatcher.rs` — admission, resource acquisition, interrupt policy (`OnSteer`) and pre-execution cancellation
  - `process.rs` — one process lifetime for Bash and SSH: timeout, process group, sandbox, resource guard, yield and background handoff
- `crates/workspace/src/` — local workspace
  - `scheduling.rs` — shared workspace, file and named-resource scheduler: atomic claims, fair queue, background conflict feedback and cancellation
  - `workdir.rs` — a subagent's own working directory (its worktree), against which the tools resolve paths
  - `spill.rs` — output too large to return: its start and end for the model, all of it in a file

- `crates/server/src/main.rs` — startup: settings, `harness plugin`, `harness provider`, `harness chrome` and `--check-plugins`, the sandbox, then what `setup.rs` builds; then the CLI or desktop API server
- `crates/core/src/setup.rs` — what a conversation is built from: the plugins with their skills, agents, hooks, MCP and language servers (rebuilt by `/reload-plugins`), the user's MCP servers, the tool set and system prompt; `--check-plugins`; background auto-updates
- `crates/core/src/util.rs` — small shared helpers: where `~/.harness` is, `${VAR}` expansion, JSON merging, shortening text and durations, random tokens, `--bare`
- `crates/core/src/settings.rs` — the settings file: its location, `--settings`, parsing into each section, editing it in place
- `crates/server/src/cli/` — terminal frontend: startup and the REPL loop (`mod.rs`), one-shot mode (`one_shot.rs`), the built-in commands and what a typed line means (`parse.rs`), running a turn with the input box under it (`turn.rs`), picking, resuming (showing their end again) and saving conversations (`sessions.rs`), what commands print line by line (`print.rs`), `--output-format json` / `stream-json` (`json.rs`), `!command`, `/btw`, `/copy` and `/export` (`actions.rs`), asking about tool calls (`approve.rs`), model question panels (`question.rs`), the status line (`status_line.rs`), `/rewind` (`rewind.rs`), the keyboard panels slash commands open (`dialog.rs`), what each bare command shows in one and running commands beside a turn (`commands.rs`), the `/model` panel for models and effort (`model.rs`), the shared stdout handle that keeps the spinner and input box drawn under the output (`output.rs`), showing a turn as it runs (`terminal.rs`), how tool calls and their results are shown (`calls.rs`), retained tool results (`tool_output.rs`), the searchable expanded conversation (`transcript.rs`), the input box while a turn runs: its text, rendering and queued messages (`input.rs`), the keys read during a turn: Esc and editing the input box (`keys.rs`), a file change as a numbered diff under its call (`diff.rs`), streaming Markdown rendering (`markdown.rs`), display-width helpers (`text.rs`), the named colors and styles it paints with (`style.rs`), the menu under the prompt: commands, project file search (`menu.rs`), shared viewport and native scrollback (`screen.rs`), prompt input, menu keys, completion, history, multi-line input, Ctrl+V and Esc Esc (`repl.rs`), reading an image or copied files from the clipboard (`clipboard.rs`)
- `crates/server/src/web/` — desktop local API: axum JSON/SSE server (`mod.rs`), background tasks and their event logs (`tasks.rs`), search over past conversations (`history.rs`), and viewing memories and importing earlier ones (`memory.rs`); the standalone browser UI was removed
- `crates/core/src/agent/` — agent loop: request → run tools → send results → repeat until `end_turn`, with the hooks around a turn and the repairs after a failed or cancelled one (`mod.rs`)
  - `calls.rs` — one response's tool calls: PreToolUse hooks, permissions, concurrent admission/execution, PostToolUse hooks, the results in call order
  - `inbox.rs` — the inbox that hands the model what arrives meanwhile: user messages (queue/steer), background subagent reports and wakeups
  - `steer.rs` — messages sent while the agent works: how the model is told, how long they wait at most, and the reminder when it does not reply
  - `deferred.rs` — deferring MCP tools behind `tool_search` once their definitions would fill a tenth of the context, and telling the model their names
  - `usage.rs` — the per-model token counts `/usage` shows, shared with the subagents
  - `compact/` — compaction: when to compact and swapping the history (`mod.rs`), the summarization request (`summary.rs`), what replaces the conversation (`handoff.rs`), token estimates (`size.rs`)
  - `fold.rs` — folding repeated tool results and shortening old session snapshots
- `crates/core/src/llm/` — LLM gateways
  - `config.rs` — providers from the settings and environment, model spec resolution, per-provider/model settings
  - `manage.rs` — `harness provider` and `/provider …`: adding and removing providers and listed models, syncing those from a gateway's model list, the default model, by editing the settings
  - `anthropic.rs` — Messages API backend (SSE into content blocks, thinking, prompt caching, refusal fallbacks, the advisor tool)
  - `advisor.rs` — the advisor: aliases, which models may advise which, `--advisor`, reading its result blocks
  - `openai.rs` — Responses API backend (history ⇄ input/output item conversion, reasoning replay)
  - `http.rs` — POST (gzip-compressed where that is on), SSE reader; marks the failures (a dropped connection, an overload, a retryable status) after which `llm::Client` sends the request again, and how long to wait
- `crates/core/src/memory.rs` — [memory](#memory): the files, the list in the prompt and the `memory_*` tools
- `crates/core/src/prompt/` — system prompts: the main agent's template (`system.md`) with its tools, environment, `AGENTS.md` and memories, and subagents' (`mod.rs`); what `/init` asks for (`init.md`)
- `crates/core/src/session/` — saved conversations: the session files, `--continue` / `--resume` flags (`mod.rs`)
  - `checkpoint.rs` — checkpoints for `/rewind`: the files `edit` and `write` change, kept as they were before each prompt, saved with the session; restoring them
- `crates/core/src/mentions.rs` — `@path` parsing and expansion into attachment blocks; pasted images' blocks
- `crates/core/src/security/` — what limits the model's tool calls
  - `permissions.rs` — permissions: the settings' rules, the modes, which calls run, ask or are refused, and asking through the frontend
  - `shell.rs` — reading a `bash` command for the rules: splitting a compound one, stripping wrappers, telling the commands that only read
  - `sandbox.rs` — the OS sandbox: config, the Seatbelt profile and bwrap arguments, the path rules `read`, `edit` and `write` check
- `crates/core/src/subagent/` — subagent definitions (`explore`, `general-purpose`, custom files), permissions, the `agent`, `message_agent` and `stop_agent` tools (`mod.rs`)
  - `worktree.rs` — git worktrees for subagents and sessions, their settings, confinement, making, settling and removing
  - `runtime.rs` — a conversation's subagents: foreground and background runs, follow-ups, stopping, reports to the parent's inbox
- `crates/core/src/extensions/` — what the settings and the plugins they enable add
  - `mcp.rs` — MCP client: server configs, connections, `mcp__*` tool adapters
  - `mcp/oauth.rs` — OAuth discovery, PKCE login, grant storage and refresh
  - `lsp.rs` — LSP client for plugins' language servers: configs, starting them on demand, JSON-RPC over stdio, diagnostics; the `lsp` tool
  - `hooks.rs` — hooks: the settings' `hooks` section, matchers, Claude Code tool names, running the commands (through `sh` or directly) and prompt hooks, and reading their answers
  - `hooks/actions.rs` — HTTP, MCP and reviewer actions, session environment files
  - `skills.rs` — skill discovery, `SKILL.md` frontmatter parsing (`context: fork` included), commands, rendering a skill (`$ARGUMENTS`, `` !`command` ``), the `skill` tool
  - `plugins/` — plugins: the settings' marketplaces, `marketplace.json` and `plugin.json`, each plugin's skills, commands, agents, hooks, MCP and language servers, its `userConfig` answers, and what of it is not used (`mod.rs`)
    - `fetch.rs` — marketplaces and plugins fetched from git or npm under `~/.harness/plugins`, kept by version; updating them, and deleting versions no running process uses
    - `archive.rs` — bounded archive downloads and extraction
    - `manage.rs` — `harness plugin` and `/plugins …`: installing, enabling, configuring and removing plugins and marketplaces by editing the settings (and the secrets file)
- `crates/core/src/chrome/` — the user's own Chrome through an extension: `--chrome`, where its files are, the message framing (`mod.rs`)
  - `tools.rs` — the `chrome_*` tools: their schemas, input checks, and the extension's answers as tool output
  - `client.rs` — the harness's end: finding a browser's host, the token, requests and their answers
  - `host.rs` — the native messaging host Chrome starts: stdio to the extension, a Unix socket to harness processes
  - `install.rs` — `harness chrome`: writing the extension, registering the host with the browsers found, status
  - `extension/` — the extension, embedded in the binary: the service worker with the tab group, the debugger, input and screenshots (`background.js`), the script that reads pages and fills in fields (`page.js`), `manifest.json`
- `crates/core/src/tools/` — `Tool` trait, registry, and `FileTracker` (shared read/edit/write state)
  - `bash.rs` — run a command via `bash -c` (timeout, `yield_time_ms` and background handoff through `runtime/process.rs`, large output saved through `spill.rs`); refuses commands that change files themselves (inline Python/Node/Perl scripts that write files, `sed -i`, heredocs or `echo` into a file), which go through `edit` / `write`; while file tools or `code` are available it also refuses shell file reads, searches and listings (`grep`, `rg`, `find`, `sed`, `cat`, `head`, `tail`, `ls`, `wc`, `awk`, `git grep`, `git ls-files`), which go through the file tools or `code`
  - `code/` — the `code` tool (code mode): the tool and its callable set, timeouts, results with the calls' images (`mod.rs`); the persistent QuickJS context on its own thread (`engine.rs`); what scripts see: `tools`, `$`, the short forms and `print` (`prelude.js`); TypeScript signatures from the tools' schemas (`signature.rs`); top-level `let`/`const` made `var` (`rewrite.rs`)
  - `read.rs` — read a text file with line numbers (`offset` / `limit` paging), an Office document extracted to text, or an image/PDF for the model to view (PDF text fallback with `pdftotext`)
  - `office.rs` — native OOXML extraction for docx/xlsx/pptx (tables, formulas and cached values, dates, charts, notes, comments), legacy/OpenDocument conversion through LibreOffice, and PDF text extraction
  - `office_author/` — built-in `office` authoring, runtime management, LibreOffice formula recalculation, layout/OOXML verification, and visual contact-sheet rendering (also exposed via `harness office-mcp`)
  - `edit.rs` — replace an exact, unique string in a file (or every occurrence with `replace_all`), so a change costs as much as the change; unique local edits can match directly, and edits to one file from one response apply in order
  - `write.rs` — create or overwrite a file atomically (temporary file and rename); an existing file must have been read in full first and be unchanged since
  - `question.rs` — `ask_user_question`: validated choices and answers, routed to the conversation frontend
  - `wait.rs` — wait for one or several background commands or subagents
  - `fork.rs` — the `fork_session` tool: copy the current conversation or a saved session into a new independent one
  - `snapshot.rs` — the login shell's environment, captured once at startup for the model's commands
  - `shells.rs` — background commands (`bash` `run_in_background`): each conversation's 8-slot set, output buffers, the `bash_output` and `kill_shell` tools, exit reports to the inbox
  - `todo.rs` — the `todo_write` tool: the model's checklist, sent whole each time (not registered: kept for re-enabling)
  - `grep.rs` — regex search via ugrep (PCRE, honours `.gitignore`, `files_with_matches` / `content` / `count` modes)
  - `glob.rs` — find files by glob pattern via ugrep (same `.gitignore` and sandbox rules as `grep`; `{a,b}` alternatives; newest first, at most `head_limit`, default 100)
  - `tool_search.rs` — `tool_search`: loads deferred tools by name, server prefix or keywords, answering with `tool_reference` blocks
  - `web_fetch.rs` — `web_fetch`: a public web page as Markdown (htmd), same-site redirects only, the rest spilled

On the official Anthropic API, tools are declared with `eager_input_streaming`, so large inputs (such as file contents for `write`) stream as they are generated. The API then no longer validates tool input, so each built-in tool parses its input into a strict struct (unknown fields rejected), and a call whose streamed JSON does not parse is not run: the model gets an `INVALID_JSON` error result instead. MCP tools keep input buffering on, so the API validates their input against the server-provided schema.

Models trained on Claude Code's transcripts (GLM, for one) often call the tools with its parameter names, which those strict structs would refuse. So before hooks, permission rules and the tool see a call, the names the tool knows are taken as its own: the file tools' `file_path` as `path`, `grep`'s `-i` as `case_insensitive` and `-A` / `-B` / `-C` as `context` (the most asked for), `bash`'s `timeout` as `timeout_ms`, `bash_output`'s `bash_id` as `shell_id`, `agent`'s `subagent_type` as `agent_type`. `grep`'s `-n` and `bash`'s `description` are dropped, and a boolean or integer given as a string (`"true"`, `"80"`) counts as one. The conversation keeps the call as the model made it.

## Adding a tool

Implement `tools::Tool` (name, description, JSON schema, async `run`; `normalize_input` when the Claude Code tool names its parameters differently) and register it in `ToolRegistry::with_defaults`.
