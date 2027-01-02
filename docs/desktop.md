# Desktop app

The Electron app in `apps/desktop` (main process) and `apps/web` (React UI). It is the other front end beside the CLI: it starts `harness --desktop`, a local JSON/SSE API server ([API reference](desktop-api.md)), and serves the UI from its own origin. Sessions are stored in SQLite at `~/.harness/data.db`; the CLI keeps its JSONL sessions separately (see [Resuming conversations](agent.md#resuming-conversations) and the [migration notes](refactor.md)).

## Build a standalone macOS app

Install the Xcode Command Line Tools, Rust, Node.js 24 and pnpm 10. Run these commands at the repository root. The first build downloads dependencies and Electron.

```sh
pnpm install --frozen-lockfile
pnpm install:app
open /Applications/Harness.app
```

For subsequent updates, quit Harness with `⌘Q` and run `pnpm install:app`. It rebuilds the app, verifies the signature and installs it at `/Applications/Harness.app`. If verification after replacement fails, the installer restores the original. Each successful upgrade keeps only the previous version in `target/backups/<timestamp>/Harness.app`. Reinstalling the same build preserves that backup. Running `cargo clean` removes it.

To build only, run `pnpm build:app`. The output at `target/Harness.app` includes the release Rust server, Electron main process, web UI and production dependencies for the host architecture. It uses the Cargo workspace version and an ad hoc signature without Apple notarization.

`pnpm test:app` rebuilds the app, copies it outside the checkout and launches it with a temporary home directory to check that the UI can reach the bundled Rust server. It also tests installation, backup rotation and rollback in temporary directories. Tests make no model calls and leave the installed app untouched.

## Electron development build

Use Node.js 24, pnpm 10 and Rust from the repository root. The first launch downloads Electron.

```sh
pnpm install --frozen-lockfile
pnpm desktop
```

`pnpm desktop` gives the terminal back after launch. You can close the shell. Closing a desktop window keeps the workspace, drafts and running tasks alive by default. On macOS, click the Dock icon to reopen the window, right-click to choose a workspace, or press `⌘Q` to quit and stop tasks. On other platforms the window minimizes to the taskbar. Running `pnpm desktop` again reuses the existing instance. For terminal logs during development, build first and run `pnpm --filter @harness/desktop start:foreground`.

Under **设置 → 后台运行**, you can disable background operation on window close and choose when to prevent idle system sleep. By default, Harness does this while any project has running or waiting tasks. Use **只要 Harness 在运行** to stay awake between scheduled tasks at the cost of extra battery use, or **跟随系统** to allow idle sleep. The display can still turn off and lock. Closing the lid, sleeping manually, losing connectivity or quitting can still interrupt tasks. These settings apply to the desktop app only.

On macOS, set `HARNESS_TEST_CHROME` to the executable inside a Chrome for Testing app bundle and run `pnpm test:desktop` to include the live extension test. It uses a temporary browser profile and local test pages. A scripted model gateway alternates reads between Chrome and Electron. The `test:desktop` list also includes `tests/steering.test.mjs`, `tests/runtime.test.mjs`, `tests/runtime-desktop.test.mjs`, `tests/archived-sessions.test.mjs` and the other desktop tests in `package.json`. The protocol, cancellation and replay checks live in `tests/runtime-protocol.test.mjs`. Live model testing requires a separate `HARNESS_TEST_LIVE_MODEL=1` run and consumes provider credits.

## Using the app

Choose **不在项目中工作** (Work outside a project) from the workspace picker above the composer or in the sidebar. All standalone chats use one root, `~/.harness/workspaces/`. Blank chats reuse a hidden draft area. Starting work creates a session subfolder. Closing or archiving preserves files. Deleting the last conversation using a dedicated subfolder permanently removes its attachments and generated files, so save anything you want to keep first. Reopen a chat under **无项目** (No project) to return to its original folder. Drafts and attachments stay in their original workspace when you switch.

The app remembers your last workspace or No project mode. First launch defaults to No project if no workspace is available. Run `HARNESS_WORKSPACE="$PWD" pnpm desktop` to work in the current directory. The app reads existing model settings. Adding a provider updates the user configuration and default model; each configured provider has a switch in the model settings that disables it and collapses its model list without deleting its settings. Desktop sessions live in `~/.harness/data.db`; CLI sessions remain in JSONL files. See the [migration notes](refactor.md).

Switch local workspaces at the top of the sidebar or open a conversation under **其他工作区**. Drafts, running tasks and open files stay with their workspace. Switching workspaces never cancels another workspace's running tasks: busy, retained or recently used workspaces (5-second grace period) are kept, and before releasing an idle workspace the app asks its backend whether it still owns running work (active tasks, calls, processes or MCP tasks). Use `⌘N` for a new chat, `⌘K` to search the current workspace and `⌘B` to toggle the sidebar. Use Ctrl on other platforms. In a Git checkout, the regular chat composer's workspace options let you inspect and switch branches.

Choose **新建项目**, enter a goal and optionally name the project. The main conversation coordinates the work. Click a task in the conversation or the **任务** pane to open its thread. Answer questions from the main conversation and inspect permission requests in the relevant thread. On narrow screens, open **任务** from the title bar. **更改** groups tracked file edits by loaded task. Open a saved thread to load its changes.

**最近聊天** lists conversations outside projects. Use **移动到项目…** in the title menu to move a conversation into or out of a project in the same workspace. The main conversation title names the project. Older groups without a recorded coordinator keep their original session roles.

Each turn groups thinking, tool calls and progress updates under **执行过程**. The count in its title is of tool calls that actually ran: each call inside a script counts, the script around them does not, and running, failed and unfinished calls are marked. Subagents are counted the same way. Expand it at any time to inspect calls or click a filename to preview it. It collapses automatically when the task finishes and stays collapsed when you reopen the conversation. The final reply, approval requests and questions stay visible. Scroll up to pause automatic scrolling and use the down arrow to return to the latest message. On wide screens the summary shows changes tracked for the task. Click the project row to review the diff.

When a turn changes files, the reply lists the paths, new files and line counts. Click a filename for its diff or **查看变更** to open the changes tab focused on that turn; the tab also has a turn picker for the whole task's review, including editor saves. Repeated edits count once, from the first version to the last write of that turn. Reviews track workspace writes by file tools such as `write` and `edit`. They exclude Bash, external editors and MCP changes. Older sessions with only pre-edit snapshots show filenames only. Binary files and files over 2 MiB have no text preview.

Open the **工作空间** panel (sidebar) to browse and preview files, inspect edits or publish versioned local artifacts; its tabs are **文件 / 预览 / 浏览器 / 终端 / 变更 / 成果**. Close an open file with the × in the preview header or on its tab; unsaved edits ask for confirmation first. Files dropped into chat are copied and referenced when you send the message. Click a pending file to upload and preview it sooner. The interactive terminal runs your commands directly on the host. Agent Bash calls require approval unless you turn on full access.

Open **浏览器** in the workspace panel to browse HTTP(S) sites. New tabs default to temporary storage. Select **此项目保留** or **跨项目保留** before opening a tab to retain sign-ins for this project or across projects. Review direct file downloads in **下载管理**.

To preview local HTML, choose **在内置浏览器打开** in the file preview, type `outputs/index.html` in the address bar, or ask the agent to open it and check the controls. Workspace HTML paths and matching `file://` URLs open in isolated temporary tabs. Pages can run JavaScript and load static assets such as stylesheets, scripts and images from their directory and its subdirectories. Hidden files, symlinks and files outside the workspace are blocked. For an app with a backend, use its HTTP(S) development server URL.

Describe the task directly. The agent prefers the built-in browser for local testing and public pages. It can use the [Chrome extension](tools.md#chrome) for existing sign-ins and shared tabs. Both browsers can work in one turn, for example "Compare my shared Chrome tab with localhost:3000."

Enable **允许自动使用本机 Chrome** in **设置 → 能力**, save and reopen the workspace. Desktop reads `desktop.chrome`, falling back to the user-level `chrome` setting (off by default). You can still request Chrome explicitly when automatic use is off.

- Send `/chrome Read my shared tab` or `/browser Test my local app` even as the first message. Only the selected browser's tools are available for that turn. The next turn returns to automatic selection.
- Use `/browser` alone to show the built-in browser and `/chrome` to check connections. In an existing conversation use `/chrome select <instance>` to choose a profile or `/chrome reconnect` to reconnect.

When you ask the agent to open a page in the built-in browser, the current conversation shows it automatically. **跟随 Agent** is on by default and shows background tabs and newly published artifacts. Turning it off still allows pages the agent explicitly presents to open. The agent can only control temporary tabs it created during this turn. After a successful turn, the last page presented to you stays open under your control. Use **接管** to pause browser commands and **交还控制** to resume. Review the page before returning control, since later snapshots or screenshots may be sent to the model.

Open **设置 → 插件** (or type `/plugins`) to manage skills, MCP connectors and plugin packages together. Use `/skills` or `/mcp` to jump to a filter. All three sources start disabled. Changes apply in the current workspace immediately, with busy tasks switching tools after their current turn; saving calls the extensions reload endpoint. Use **重新加载扩展** or `/reload-plugins` in other open workspaces.

- **Skills** can be added from a standalone `SKILL.md`, disabled individually or inserted into chat. Desktop reads `~/.harness/skills`, `~/.claude/skills`, `~/.agents/skills` and user commands in `.harness/commands` and `.claude/commands`; project-level skill and agent directories are not read in the desktop app. Skills cannot register hooks or change permission grants there.
- **MCP connectors** support editing and importing user `mcpServers`, inspecting tools, retrying failed connections and disabling individual servers. When enabled, saving connects automatically. Only add trusted commands, as MCP processes run outside the command sandbox. Desktop-only overrides are stored in `desktopDisabledSkills` and `desktopDisabledMcpServers`.
- **Plugins** share the CLI loader and cache. Select a marketplace to preview and install a package. Plugin skills and commands require skill loading, and plugin agents require subagents. Desktop excludes plugin hooks, MCP/LSP servers and `bin/`, as well as project skills, plugins and agents; project instructions (`AGENTS.md`) are still loaded.

Use **能力** for full access, subagents and Chrome automation. These changes apply after reopening the workspace. Full access skips individual confirmations for Bash, SSH and file edits while keeping the user's `permissions` rules. Custom agents load from `~/.harness/agents` and `~/.claude/agents`. Desktop removes automatic memory, background starts, initial prompts and worktree isolation from user and plugin agents.

Each desktop MCP server has an eight-second startup budget covering initialization and tool discovery. A timeout retains the failure status and cleans up its stdio process, allowing the window to open. CLI retains its existing connection timeouts.

Tasks expose the tools of every enabled capability: file tools, Code Mode, browser, artifacts, Skills, [memory](agent.md#memory) and history search, plus MCP tools, built-in subagents and configured SSH targets when enabled. Approval is independent and remains in effect. A conversation keeps its original tool set through provider reload, session resume and forks. The CLI shares the same tools and the same agent loop, but reads its own JSONL session store rather than the desktop's `data.db`.

You can send a message while a task runs. A message is listed above the composer and joins the conversation once the model reads it; until then you can take it back to edit it. The model replies to it first, then goes on. Messages have two delivery modes: **steer** (Enter, the default) requests a boundary now — a foreground command moves to the background as its `shell_id`, a script stops at that command, and an unfinished model request is given up after a one-second grace and sent again with the message — while **queue** (Option+Enter, Alt+Enter elsewhere) waits for a natural boundary after the current tool batch or reply. Other actions already dispatched may continue. Stop cancels the current turn, kills foreground process groups, repairs the history and keeps unread queued messages; background commands stay until stopped. The activity menu shows running calls and their wait reason (permission, resource, capacity, steering handoff, post hooks, waiting tasks), background processes and running long-lived MCP tasks (`mcp_N`), lets you stop either, and the composer ring shows context use and compacts idle conversations. The sidebar summary shows subagents compactly with status icons and counts; expand it to see each subagent's details and stop controls. Subagent states and transcripts are saved with the conversation and reappear after a restart. Schedules are scoped to the workspace, [memory](agent.md#memory) to the repository. See [Runtime and scheduling](cli.md#runtime-and-scheduling) and [docs/architecture-runtime.md](architecture-runtime.md) for the full model.

### Project history

**搜索历史对话** in the project task panel searches the visible text of unarchived conversations in this workspace and project, including short Chinese phrases. In a project the model can do the same with `session_search` and `history_read`. Moving or deleting a session changes its search visibility.

Scheduled tasks support one-time or repeating execution while that workspace's backend is running. They retain the normal approvals, do not wake the computer and do not start the app. Missed repeating slots merge into one catch-up run, and an active preceding run delays the next one. A crash after claiming a slot can skip that run. Pausing or deleting a schedule prevents future launches. Stop an already launched conversation separately.

Local execution status and the OS command sandbox appear under **能力** in settings. Configure `sandbox.enabled` to use macOS Seatbelt or Linux bubblewrap. The interactive terminal and MCP processes have their own execution boundaries. SSH is an explicit remote shell tool, while file tools, previews and checkpoints remain local. Add targets to the user settings and reopen the workspace.

```json
{
  "desktop": { "skills": false, "mcp": false, "subagents": true, "plugins": false, "full_access": false },
  "ssh": {
    "targets": {
      "build": { "host": "build.example.com", "user": "alice", "directory": "/srv/project" }
    }
  }
}
```

SSH requires Bash on the remote host, previously trusted host keys and noninteractive key or agent authentication. It uses fixed OpenSSH options with strict host-key checking and no forwarding. The local command sandbox also constrains the SSH client. It provides no remote sandbox, file synchronization or detached-process recovery. Cancellation closes the connection, while detached remote processes may continue. See [SSH targets](settings.md#ssh-targets).
