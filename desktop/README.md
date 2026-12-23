# Harness Desktop

A native desktop client for [harness](../README.md), written in Go with
[MyGo](https://github.com/egoist/mygo). It draws its own UI — there is no
webview and no TypeScript frontend — and talks to the harness web API over
loopback HTTP and server-sent events.

The composer shows the current request phase and the number of response bytes
received by Harness, including SSE framing and keepalives. After 10 seconds
without new data it shows how long the stream has been quiet.

Each turn has one disclosure above the answer for intermediate replies,
provider-supplied thinking text, tool calls and image previews. While folded,
it shows a live preview of the latest thinking line. Click **已用时** to
view all steps as they arrive. When the turn finishes, the steps fold into
**用时**. Older turns without a saved duration use **处理过程**.
The answer, deliverables and pending requests stay visible.
Providers that send only a thinking signal get a status indicator without
an empty section. The transcript requests these events with the
`X-Harness-Thinking: 1` header. Notification subscriptions omit it.

When a task finishes or errors while you are away from its conversation, the
app sends a grouped desktop notification. A waiting permission request or
`ask_user_question` is shown as a single reminder per task and request type,
updated as requests are answered. Notifications are scoped to their project:
clicking one switches to that project, opens its task and scrolls to the latest
event, while tasks in background projects keep running and notifying. The app
suppresses notifications for the
conversation currently visible in a focused window and clears notifications
when the app returns to the foreground. macOS notifications require running
the packaged `.app` and allowing Harness in System Settings. If system
notifications are unavailable or denied, Harness shows an in-app toast.
**设置 → 通知** turns desktop notifications on or off, explains the system
permission state, opens macOS
notification settings and sends a test notification. That preference is
saved locally in `preferences.json` under the app's user data directory
(`~/Library/Application Support/Harness` on macOS), not in the server's
`settings.json`, and applies immediately.

Use **文件 → 打开项目…** (⌘O) or **+ 打开项目…** in the sidebar to add one
or more folders. Choose **独立会话** in the composer's project menu to start
a conversation in a dedicated, persistent directory under the app's user data
folder, without using an existing project folder. Each project has its
own server, conversation, drafts and
composer choices. After pressing Enter, you can immediately switch to another
project and send there, even while the first project still shows **发送中**.
The conversations run concurrently. Each project keeps its own replies and
any drafts that failed to send.
With several projects open, each folder shows five conversations, with
live tasks first. Every project row has its own **新对话** button that
switches to that project and starts a new conversation there. Click
**展开显示** to see more, click a conversation to go straight to it, or
click the active folder to fold its list. Search includes hidden rows across
all open projects. Multi-select applies to one project.

Close a project from its context menu or **文件 → 关闭当前项目**. On the next
local launch, the app restores the folders and active project from
`preferences.json`, skips missing directories and loads each folder's history.
Launching again with `--dir` adds the folder to the existing window.
With `--server`, the initial project uses the attached server and additional
folders start local servers.

On macOS the title bar is integrated into the window while keeping the
native traffic lights. The sidebar opens with ⌘B; ⌘K opens it and focuses
session search, and ⌘N returns to the new-chat composer. The welcome screen
centers the input and offers prompts that fill it without sending.

The app's own look is warm paper by day and neutral ink at night, with a
single ember accent: the sidebar sits only a shade from the canvas, the
Harness mark is a gradient monogram in the sidebar, and the welcome hero keeps
just the quiet monogram. Secondary actions are quiet text buttons, and the
welcome screen's three prompts are quiet inline actions rather than cards.
The sidebar's open row carries an accent rail.

The transcript and composer share a centered reading column in both light
and dark mode. Consecutive tool calls collapse into **执行记录**, which shows
how many calls are running or failed. Expand it to inspect individual calls
and results. Permission and question cards always stay outside those
collapsed groups. `edit` and `write` appear as their own expanded file-change
cards, with a path and added/removed counts, dual old/new line numbers, tinted
red/green change rows, and `⋮` gaps; long changes can be opened in **审阅此改动**.
Long conversations offer
**回到最新消息** when scrolled away from the end. Drag to select chat text,
including across messages separated by tool cards, and press ⌘C (Ctrl+C on
Windows and Linux) or choose Copy from the context menu. To copy one whole
message, right-click it and choose **复制整条消息**; assistant messages are
copied as Markdown source. No message copy buttons take up transcript space.

Code blocks show a language label and line count. Click the language to fold
or reopen the block. Once the block finishes streaming, **复制代码** copies
just the code, and **放大** opens a read-only view with line numbers, wrapped
lines and adjustable type size. Press Escape to return to the conversation.

While a task runs, a status line above the composer reports reply generation,
active tools and background waits, alongside how long the task has been
running. The same elapsed time appears in the task header and the sidebar's
task rows, updating once a second. The task header and history row show the
latest saved duration when you reopen a session. **前往处理** scrolls to an outstanding permission or
question without accepting it. Replayed question results are read-only, not
requests for another answer.

User messages and tool results show embedded PNG and JPEG thumbnails,
including in replayed conversations. Expand the turn to see tool thumbnails.
Click to enlarge, use **上一张** and **下一张** to browse the group, and press
Escape to close. Decoding runs off the UI thread, with an 8 MiB, 16 megapixel
and 16,384 pixels per side limit per image. The viewer does not fetch remote
images or save them to disk.

**文件改动** opens a read-only review of successful edit and write calls in
this conversation. Pick a file operation on the left or **审阅此改动** in an
expanded tool card. Edits support unified and side-by-side views; line
numbers and counts refer to the supplied snippet, not the whole file.
Writes show the submitted content. This is a record of operations, not a
Git diff; changes made via shell commands or other tools are not included.

File paths in assistant replies can be viewed without leaving the app: an
existing file named in inline code or a Markdown link becomes a link, and a
finished reply also lists its document deliverables under **交付文件** —
existing Office documents (Word, Excel, PowerPoint and their legacy or
OpenDocument forms), PDFs and Markdown files it names in inline code, links,
bare absolute or `~/` paths, or workspace-relative paths. Source code,
configuration and data files such as `go.mod` or `main.go` stay ordinary
links and are not listed as delivered files. Clicking a file link or card
shows the file in Quick Look on macOS, or opens it with its default
application where Quick Look is unavailable; its context menu opens it in
the default application, reveals it in Finder, or copies its path.
Successful write and edit cards also offer **预览** and **在访达中显示** for
the file they changed.

The composer works like the CLI's input box:

- The **current project** button names the active project and opens a
  menu of the open projects plus **打开项目…** and **独立会话**. Picking
  another project in a new conversation starts a new chat there and carries
  the unsent draft along (unless that project already has a new-conversation
  draft of its own); in an open conversation it switches to that project.
- The **model** button shows the model and a five-bar effort meter. Its
  tooltip includes the subagent model. Click to open the searchable model
  menu, choose an effort level, or set the subagent model. A running task
  switches at once; a new conversation carries the choice into its first
  message.
- Beside the pickers, a context meter shows the task's context window usage
  — tokens used of the window and percentage, with a small bar that turns
  amber at 70% and red at 90%; its tooltip has the remaining tokens. It
  updates after each model response and compaction from provider-reported
  usage plus new content since.
- A new conversation can be started in a git worktree of its own with the
  **worktree** checkbox beside the pickers; the task's subagents inherit
  that worktree, and an isolated subagent's card names its branch.
- `/` opens the command menu: the built-in commands (`/model`, `/effort`,
  `/clear`, `/compact`, `/init`, `/resume`, `/fork`, `/rewind`, `/tools`, `/skills`,
  `/agents`, `/mcp`, `/plugins`, `/tasks`, `/stop`, `/permissions`,
  `/settings`, `/help`), the skills, and `/model <model>` and
  `/effort <level>` entries — filtered and word-counted like the CLI's menu.
- `@` completes project files from the git index (tracked and untracked,
  non-ignored), ranked like the CLI's: the directory typed so far first,
  then file names, then paths, hidden entries only when you type a dot.
  A directory keeps its `/` and the menu stays open; a file adds a space;
  a path with whitespace is quoted.
- **Ctrl+V** attaches the clipboard's image to the draft, as the CLI's
  Ctrl+V does: the image stands in as `[Image #n]` and goes with the
  message while that placeholder is still in it. A thumbnail above the text
  previews it (click to enlarge); delete the placeholder or click the image's
  remove button to drop it. Cmd+V (and the Edit menu's Paste) attaches it too
  when the clipboard holds an image and no text. Sent images stay previewable
  in the user's message, and replayed conversations show them too.
- Drafts and their pasted images are kept separately for each conversation
  while connected to the same server. Failed sends leave the draft in place.
  Drafts are not saved to disk or carried over to a restarted server.

**文件 → 设置…** (⌘,) opens a two-pane dialog — the sections sit in a left
sidebar grouped under 模型, 扩展 and 高级, the chosen section's settings live
in cards on the right, and the save bar at the bottom names the settings
file. It edits that file in the app — what the browser console's pages do,
without leaving it: providers and models (protocol,
base URL, API key, model list, token limits), the default model, the
subagent model, the effort and the advisor, MCP servers (added from fields
— a stdio command with its args and env, or an HTTP URL with its headers —
or imported as pasted JSON), a plugin browser, plus the skills, agents and
tools the server reports. The **DeepSeek** section is apart from the model
configuration: it holds the API key `deepseek_search` and `deepseek_fetch`
run with (`deepseek.api_key`, or `DEEPSEEK_API_KEY` in the environment when
the field is empty) and says which one is in effect now.

The **通知** section under 应用 is the desktop app's local notification
preference: its switch applies immediately, shows whether system
notifications are available or denied, and offers **发送测试通知** and
**打开系统通知设置**.

The provider dialog's **获取模型…** fetches the provider's `/v1/models` list
into a searchable picker rather than appending every model: the models
already in the field start checked, the fetched ones start unchecked, and
确定 writes back only the checked ones. Under the model list, every model
has an **编辑** dialog for its own `max_tokens`, `context_window`, `effort`,
`price`, `extra_body` and **支持多模态（图片 / PDF 输入）** switch; with that
switch off, pasting or sending an image is refused with a notice, and images
a tool returns become text placeholders for that model.

The plugin browser is what `harness plugin …` does, in the app: **已安装**
lists each plugin with what it adds or why it failed, and turns it on or
off, answers its settings again and uninstalls it; **市场** adds and removes
marketplaces (`owner/repo`, a git URL, a directory or a marketplace.json);
**发现** browses what a marketplace offers, and installing one opens a
preview of what it adds plus a form for the settings its `userConfig` asks
— sensitive answers go to `~/.harness/plugins/secrets.json`, never into the
settings file or anything the model reads. Every action goes through the
server's `/api/plugins` endpoints and applies at the next start; the app
offers **保存并重启服务** for that. `/plugins` opens this browser.

The model fields
suggest the server's models as you type but accept any `provider/model`;
the effort is picked from the same meter chips the model menu uses. A JSON
section edits the whole file; **保存并重启服务** applies MCP and sandbox changes,
which only take effect on a restart.

From a task's header you can **Fork** it into a new idle conversation with
the **Fork** button, or from its `⋯` menu **rewind to a checkpoint** or
**delete** it; right-clicking a task or a history session in the sidebar
offers **Fork 为新会话** too. With one project open or during multi-select, the sidebar shows two lists.
**任务**
holds the tasks still running or waiting, plus a finished one whose
conversation was never saved at all — cancelled mid its first round, where
nothing reached the disk — which stays there until a turn saves a session;
**历史会话** holds the saved conversations — the set the CLI's `/resume`
lists for the workspace, minus the ones a running task holds — newest
first, so a finished conversation lands there on its own. Opening history
replays the saved conversation without starting a model turn. Sending a
message moves the conversation back to 任务 until it finishes. The sidebar
searches both lists, resizes by dragging its divider, and groups 历史会话
by date (今天 / 昨天 / 近 7 天 / 更早); folding it away (⌘B) gives the
conversation the whole window. A history session an open task still holds
can only be removed through that task — its **删除** offers to delete the
task, which the server allows.

Deleting asks for confirmation in a dialog whose **删除** button starts
focused: `Enter` confirms, `Esc` cancels, and `⌘Enter` / `⌘⌫` confirm from
anywhere in it. `⌘⌫` (or **文件 → 删除当前任务**) deletes the selected task
outside the dialog. **历史会话** also deletes in batches: **多选** (or
right-clicking a session → **多选**, or `⌘`- / `Shift`-clicking a session,
or `⌘⇧⌫`) starts picking; clicking rows toggles them, `Shift`-click picks a
range, and **全选** / **取消全选** applies to what the search shows. A
footer bar shows the count with **删除所选** (or `⌘⌫`, or `⌘⇧⌫` again) to
open one confirmation for every picked session; a picked session held by
an open task is deleted together with its task.

## Requirements

- Go 1.27.3 or newer. The module declares the toolchain; Go downloads it when
  `GOTOOLCHAIN=auto`.
- A built `harness` program. From the repository root:

  ```sh
  cargo build --release
  ```

  The app looks for `harness` next to itself (`harness`,
  `../Resources/harness`, `../../Resources/harness`), then in
  `target/release` and `target/debug` of the workspace, and finally on
  `PATH`. `HARNESS_BIN` overrides all of these. Preferring the bundled or
  workspace build keeps the desktop from starting an older installed
  `harness` that lacks the task summary fields the notification watchers
  need.

## Run

```sh
cd desktop
go run .
```

Run from this directory and the workspace becomes the first project, the
repository around it. `--dir` adds and selects another project; while the app
runs, open or switch projects from the sidebar or **文件 → 打开项目…** (⌘O).
Closing and relaunching reopens the projects that were open, with the last
active one selected.

```sh
go run . --dir ~/code/project
go run . --harness /usr/local/bin/harness
```

To attach to a harness server you started yourself:

```sh
harness --web=127.0.0.1:8787
go run . --server http://127.0.0.1:8787 --token "$TOKEN"
```

The startup line of `harness --web` prints the token in its URL.

## Build

```sh
cd desktop
go tool mygo build -skip-dmg
open build/darwin-arm64/Harness.app
```

`mygo build` produces a signed `.app` (and a `.dmg`, unless `-skip-dmg` is
given). To include the server on Apple Silicon, place the release build at
`resources/darwin-arm64/harness` before running the build command so MyGo
signs it with the app. Otherwise set `HARNESS_BIN` or install it on `PATH`.

Tests:

```sh
go test ./...
```

The integration test starts a real server and replays a saved session;
point it at a built binary:

```sh
HARNESS_TEST_BIN=$PWD/../target/release/harness go test -run TestBackendWithHarness
```

It sets `HARNESS_SANDBOX=0` because a test process may itself run inside a
sandbox, where harness cannot start its own.

To render light and dark welcome, chat, card, dialog and settings previews
with sample data, set `HARNESS_DESKTOP_PREVIEW_DIR` to an existing directory
and run `go test -run TestDesktopPreview -count=1`. This does not read your
chats or start a server.

## Settings

| Flag | Environment | |
|---|---|---|
| `--dir` | `HARNESS_DESKTOP_DIR` | workspace to open and select as a project |
| `--harness` | `HARNESS_BIN` | path to the harness program |
| `--server` | `HARNESS_DESKTOP_URL` | attach to this server instead of starting one |
| `--token` | `HARNESS_DESKTOP_TOKEN` | token for `--server` |

The app passes its own random `HARNESS_WEB_TOKEN` to a server it starts, and
keeps the server's stdout and stderr in a ring buffer for the error banner.

## What is not here yet

- Document attachments embedded in a tool result (such as a PDF returned
  by `read`) still show as a note rather than inline; files on disk,
  including PDFs and Office documents, preview in Quick Look from a reply's
  file links and **交付文件** cards.
- Sessions can be deleted one at a time or in a batch picked from 历史会话
  (right-click one → 删除 / 多选), and deleting a task deletes its saved
  conversation too; renaming a session is still not here.
- The diff is computed from the tool call's own input (`old_string` /
  `new_string` / `content`), because the web API does not send the tool's
  whole-file `before`/`after`. An edit therefore shows its changed hunk
  without whole-file context lines, and an updated `write` shows the new
  content rather than a before/after diff.
- Skills and agents are files on disk (`.harness/skills`, `.harness/agents`,
  and the `.claude` equivalents); the settings dialog lists them but edits
  them nowhere — add or remove them in those directories.
- The browser console's plugin page stays a read-only list of what the
  server loaded; the browser above (and the `/api/plugins` endpoints it
  uses) is where plugins are installed, configured and removed.
- `.mcpb` / Desktop Extension bundles are still left out with a warning
  when a plugin names one; its MCP server has to be declared as JSON.
