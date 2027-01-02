# CLI reference

How the `harness` command and its REPL behave. Configuration is covered in [settings.md](settings.md), permissions and the sandbox in [permissions.md](permissions.md), hooks in [hooks.md](hooks.md).

## Options

```text
Usage: harness [OPTIONS] [PROMPT...]
       harness mcp <command>      Sign in to remote MCP servers (harness mcp help)
       harness plugin <command>   Install and manage plugins (harness plugin help)
       harness provider <command> Add LLM gateways and models (harness provider help)
       harness chrome <command>   Set up the browser extension the chrome_* tools use (harness chrome help)
       harness office <command>   Manage the Office authoring runtime & skills (harness office help)
       harness office-mcp         Run the Office authoring & verification MCP server over stdio

With no PROMPT, starts the interactive REPL; with one, runs it and exits. After `--`,
everything is the PROMPT, `-c` or `--sandbox` too; an unknown option is refused.
```

| Option | |
|---|---|
| `-c`, `--continue` | continue this directory's latest conversation |
| `-r`, `--resume [ID]` | resume a conversation; without an ID pick from this directory's list; a unique prefix of the ID is enough |
| `--desktop` | serve the local desktop API (prints a JSON handshake; see [desktop-api.md](desktop-api.md)); accepted only as the sole argument, and not with `--worktree` |
| `--sandbox`, `--no-sandbox` | turn the OS [sandbox](permissions.md#sandbox) on or off for this run, overriding `HARNESS_SANDBOX` and the settings |
| `--chrome`, `--no-chrome` | give the model the `chrome_*` tools for this run, or leave them out ([Chrome](tools.md#chrome)) |
| `--settings FILE` | read settings from FILE instead of `~/.harness/settings.json` (also `--settings=FILE`) |
| `--plugin-dir DIR` | load a plugin, a directory of plugins or a zip for this run (repeatable) |
| `--plugin-url URL` | load a plugin from a git or HTTPS zip URL for this run (repeatable) |
| `--check-plugins` | load the enabled plugins (and `--plugin-dir`), start their MCP servers, check their language-server commands, say what loaded and what was left out, and exit non-zero if anything failed |
| `--bare` | start lean: no plugins, hooks or MCP servers from the settings, no skills, commands or custom agents from the directories, no `AGENTS.md`, and no memory; providers, the sandbox and the built-in tools and agents stay, and `--plugin-dir` still loads its plugins |
| `--worktree[=NAME]` | work in a git worktree of the repository, on branch `harness/NAME` |
| `--permission-mode MODE` | `default`, `acceptEdits`, `plan` or `bypassPermissions` ([permissions](permissions.md)) |
| `--agent NAME` | use an available agent definition for this CLI conversation |
| `--advisor MODEL` | consult `provider/model` for this run, or `off` (see [Advisor](settings.md#advisor)) |
| `--output-format FORMAT` | one-shot output: `text` (default), `json` or `stream-json` |
| `-h`, `--help` | print the options |
| `-V`, `--version` | print the version |

`harness /<skill> [args]` runs a skill directly in one-shot mode. `--web` was removed: the standalone browser UI is gone, and the flag now fails with a message pointing at the desktop app.

Other flags may be written with `=` (`--settings=FILE`, `--advisor=MODEL`, `--output-format=json`, ...).

## Environment variables

| Variable | |
|---|---|
| `HARNESS_SETTINGS` | read this settings file instead of `~/.harness/settings.json` (`--settings FILE` wins) |
| `HARNESS_MODEL` | `model` from the settings, else the first listed model of the first enabled provider (providers are walked in alphabetical order) |
| `HARNESS_SUBAGENT_MODEL` | `subagent_model` from the settings, else the main model |
| `HARNESS_MAX_TOKENS` | `max_tokens` from the settings, else `64000`; provider and model overrides win |
| `HARNESS_EFFORT` | `effort` from the settings, else `high` |
| `HARNESS_ADVISOR_MODEL` | `advisor_model` from the settings, else none; `off` turns it off (`--advisor` wins) |
| `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` | implicit `anthropic` provider |
| `OPENAI_API_KEY`, `OPENAI_BASE_URL` | implicit `openai` provider (Responses API) |
| `DEEPSEEK_API_KEY` | `deepseek_search` / `deepseek_fetch` key when `deepseek.api_key` is unset ([tools](tools.md#web-pages)) |
| `HARNESS_SANDBOX` | `1`/`true`/`on`/`yes` or `0`/`false`/`off`/`no`: turn the [sandbox](permissions.md#sandbox) on or off (the flags win) |
| `HARNESS_TEMP_GC`, `HARNESS_TEMP_TTL_HOURS`, `HARNESS_TEMP_GC_DRY_RUN` | tuning for the temporary-file cleanup task |
| `HARNESS_PROJECT_DIR` | set for [hook](hooks.md) commands to the directory the harness started in |

## Scripting

`--output-format json` makes a one-shot run print a single JSON object on stdout when it is done, and nothing else: `type` (`result`), `result` (the model's last answer), `is_error` and `error`, `session_id` (for `--resume`), `model`, `requests`, `duration_ms` and `usage` (input, cache read and write, output tokens). The exit code is 0, 1 on an error, or 130 when interrupted. As in text mode, the run waits for the background work it started (background commands and subagents).

`--output-format stream-json` prints one JSON object per line as the run goes: `init` (session, model, cwd, tool names), `text` (each finished block of the answer), `tool_call` and `tool_result` (paired by `id`), `note`, `usage` per request, `retry`, `compact`, `hook`, `advisor` / `advisor_result` / `advisor_refused`, and finally the same `result`.

```sh
harness --bare --output-format json "list the TODO comments in src" | jq -r .result
```

## REPL

The assistant's Markdown is rendered as it streams (a line at a time; tables are aligned once complete). Tool calls show as `● bash(cargo test)` with the first lines of their result, a foreground subagent's calls are listed under its `agent` call, a background subagent gets a line when it ends, and a spinner shows what is running. Each turn ends with its time, output tokens and context size. When stdout is not a terminal, text is printed as is, without styling or the summary; in one-shot mode errors go to stderr and the exit code is non-zero.

On an interactive terminal, startup claims the current screen and places the conversation at the top, preserving the shell and conversation in native terminal scrollback. The input box stays between two rules at the bottom, while waiting and while a turn runs. Commands and files open a menu below it; the box moves up to make room. One renderer handles text wrapping, cursor placement, menus and resizing, including when `NO_COLOR` disables colors. After a terminal reset or clear, the next edit, resize or running status redraw restores the viewport.

What you type while the model works goes into it: press Enter (steer) and the message is listed above the box until the model gets it at the next boundary, which a steer requests right away — a running foreground command moves to the background with its `shell_id`, a script stops at that command, and an unfinished model request is given up after a one-second grace and sent again with the message; if the model was writing its answer, it carries on instead of ending the turn. A message that has not been read yet can be taken back with ↑; the desktop app also queues messages with Option+Enter and offers a withdraw button. `@path` mentions, Ctrl+V and the command and file menus work there too; history only at the prompt.

A `/command` that leaves the conversation as it is runs at once, beside the turn, as in Claude Code: `/model`, `/effort`, `/advisor`, `/permissions`, `/help`, `/skills`, `/tools`, `/mcp`, `/agents`, `/tasks`, `/stop`, `/sandbox`, `/chrome` and `/memory`. Their panels open in the box's place and stay open if the turn ends meanwhile; a model or effort chosen then is used from the next message, so a turn's requests stay on one model. Other commands (`/clear`, `/compact`, `/rewind`, `/usage`, `!command`, skills and the like) wait for the turn to end.

Each completed tool call is printed together with its own result, including repeated calls to the same tool in a concurrent batch. The normal transcript shows a compact preview. Press Ctrl+O or run `/output` to browse the expanded conversation: prompts, reasoning, replies and all retained tool results appear together, with commands above their output. Press `i` or Tab to show/hide full JSON inputs and call IDs. Use ↑/↓ or `j`/`k` to scroll, PgUp/PgDn or Space/`b` to page, Home/End or `g`/`G` to jump to the beginning/end, `/` then Enter to search, and `n`/`N` for the next/previous match. Esc cancels an active search; otherwise Esc, `q` or Ctrl+O closes the viewer. It opens at the bottom and follows new output until you scroll up; `G` resumes following. The footer stays at the bottom. This also works while the model runs without submitting or discarding your input draft. `/resume` restores saved conversation content, and `/clear` clears the viewer. Full returned text means the text retained by the tool; a tool's own output limits still apply (for example, `bash` returns up to 24,000 bytes per stream at the top level, see [Large outputs](#large-outputs)).

When an important choice or missing requirement needs your input, the model can call `ask_user_question` instead of ending its reply with options. In the interactive REPL, a question panel replaces the composer: the question, then numbered options with their descriptions under them, the last one (“Type something.”) taking a custom answer. ↑/↓ or Tab selects, Enter submits, and typing switches to the custom answer. The answer then shows under the call in the transcript (`⎿ Answered: …`). Esc cancels without choosing; Ctrl+C interrupts the turn. PgUp/PgDn scroll long questions and descriptions. Your existing composer draft stays intact, and the model continues the same turn with your answer. Each call asks one question (the question text is limited to 4,000 bytes) with 2–6 options, or free text only; a custom answer is always available (drafts up to 16,000 bytes). A steer message supersedes a pending question. Concurrent questions are shown one at a time in the terminal, including questions from subagents. The desktop app shows the question as one card in the conversation. This works with the default `bypassPermissions` mode and in plan mode, independently of tool approval. One-shot/JSON runs and redirected input return `unavailable` immediately so the model can present the question in its reply. No cancellation or unavailable response counts as consent.

Interactive command panels take the input box's place and are framed the way it is: a rule carrying the panel's title (and, for a long list or text, where it is scrolled to), the content, a rule, and one line with the keys that do something at that moment. Each item's description sits beside its name when there is room, and the selected one's is shown in full underneath when it doesn't fit; a mark before a name shows the choice in effect (`✓`) or a state (`●` on or running, `✗` failed, `○` off). ↑/↓ (or PgUp/PgDn) selects, Enter takes the selection, → or Tab opens an item's details where it has more to show (↑/↓ scroll them, Esc or ← returns), and Esc cancels or goes back. A list too long to show whole scrolls and filters by what you type; shorter ones take no filter. Bare selection commands open such panels: `/model`, `/effort`, `/advisor`, `/permissions`, `/resume`, `/rewind`, `/stop`, `/provider`, `/plugins` and `/memory`. `/help` shows the commands and, after Tab, the keyboard shortcuts; it and `/skills` can insert a command into the input box for you to edit before running it. `/tools`, `/agents`, `/mcp` and `/tasks` open lists to look through, where Enter opens the selected item's details; `/usage` (how full the context is, as a bar, and the tokens by model) and `/sandbox` are read-only sheets. `/stop`, `/tasks` and `/skills` just say so when there is nothing to show, and `/rewind` offers to restore the code only when it changed and can be restored. Commands with explicit arguments and redirected input print lines instead; what a command did, or why it did nothing, shows under its line after `⎿`. `/clear`, `/compact`, `/reload-plugins`, `/exit`, `/btw`, `/copy` and `/export` remain direct actions; `/init` starts a turn ([project notes](agent.md#project-notes)).

| Command / key | |
|---|---|
| `/help` | browse commands (Enter inserts one into the prompt) and, after Tab, the keyboard shortcuts |
| `/model [spec]` | configure main/subagent models and effort, or switch the main model directly to `<provider>/<model>` (see [settings](settings.md#model-panel)) |
| `/provider [command]` | open provider management; `/provider add`, `remove`, `enable`, `disable`, `list`, `default`, `model add`, `model remove`, `sync` work as `harness provider` does and apply at once ([settings](settings.md#llm-gateways)); `/providers` is an alias |
| `/effort [level]` | choose reasoning effort, or set it directly: `low`, `medium`, `high`, `xhigh`, `max`, or `auto` (also `default`) for the configured one |
| `/advisor [model\|off]` | choose a provider/model or turn the advisor off and save the selection |
| `/chrome [select ID\|reconnect]` | check Chrome connections, pick an instance for this conversation or reconnect to its pinned one ([Chrome](tools.md#chrome)) |
| `/clear` | start a new conversation |
| `/compact [focus]` | summarize the conversation to free context ([compaction](agent.md#compaction)); `focus` says what the summary should keep |
| `/resume [id]` | pick up an earlier conversation from this directory ([sessions](agent.md#resuming-conversations)) |
| `/fork [id]` | copy this conversation or a saved one into a new session; the current conversation stays open and the new id is printed |
| `/rewind` | go back to before an earlier prompt, with the code, the conversation or both ([rewinding](agent.md#rewinding)) |
| `/memory` | show what is [remembered](agent.md#memory) and where the files are (viewing only; edit the files or use the desktop panel); `/memory tidy` has the model propose a cleanup, `/memory on` and `/memory off` turn it on or off |
| `/init` | start a turn that creates or updates [AGENTS.md](agent.md#project-notes) |
| `/usage` | show the tokens used since the REPL started, per model (requests, input, cache reads and writes, output; subagents and compaction included, kept across `/clear` and `/resume`), about what they cost for models whose price is configured, and about how much of the context window the conversation takes |
| `/tools` | browse the tools; Enter shows one's full description and input schema |
| `/output` | browse the expanded conversation; also Ctrl+O while running |
| `/skills` | browse discovered skills; Enter inserts an invocation |
| `/agents` | browse subagent types, models, permissions and tools |
| `/tasks` | list the subagents, [background commands](#background-commands) and long-lived MCP tasks (`mcp_N`) this conversation started |
| `/stop [id]` | choose one or all running tasks to stop; an id stops that subagent or background command (`shell_1`), MCP task (`mcp_1`) or runtime task (`t_N`) directly |
| `/mcp` | browse MCP servers: whether each connected, its tools and its log file |
| `/plugins [command]` | open plugin management; `/plugins update` fetches their latest versions, and `/plugins install`, `uninstall`, `enable`, `disable`, `configure`, `validate PATH`, `list --available`, `marketplace …` work as `harness plugin` does ([plugins](plugins.md)); `/plugin` is an alias |
| `/reload-plugins` | load the plugins, skills, commands, agents and hooks again from the settings, for the next conversation: at once if this one is empty, else from `/clear` or `/resume` on |
| `/sandbox` | show what the sandbox allows ([sandbox](permissions.md#sandbox)) |
| `/permissions [mode\|rules]` | choose the permission mode, set it (`/permissions plan`), or list the rules ([permissions](permissions.md)) |
| `!command` | run `command` yourself, as the model's `bash` would (in the sandbox when it is on); its output is shown, and goes to the model with your next message. The conversation runtime registers the command and its workspace claim. It waits for exit or Ctrl-C and reports conflicts with background holders promptly |
| `/btw <question>` | ask a side question about the conversation: the model answers from what it already knows, without tools, and neither the question nor the answer is kept in the conversation. One request with the same prefix, so it reads the prompt cache |
| `/copy [n]` | copy the model's last reply (or the `n`th latest) to the clipboard: `pbcopy`, `wl-copy`, `xclip` or `xsel`, else the terminal (OSC 52, which works over SSH where the terminal allows it) |
| `/export [file]` | write the conversation to a Markdown file (`harness-<session>.md` by default): prompts, replies, and each tool call with the start of its result |
| `/<skill> [args]` | run a skill directly (also works one-shot: `harness /greet Bob`) |
| `/exit`, `exit`, `/quit`, Ctrl-D | quit (`exit` or `quit` only when alone on the line) |
| Esc | interrupt the running turn, like Ctrl-C |
| Esc Esc | at an empty prompt: `/rewind` |
| Shift+Tab | the next [permission mode](permissions.md): `default`, `acceptEdits`, `plan`, `bypassPermissions` |
| ↑ while a turn runs | take the queued messages the model has not got yet back into the input box, to edit |
| Ctrl-C | interrupt the running turn: foreground commands and their process groups are killed, background commands keep running (stop them with `/stop`), unread queued messages go back to the input box, and the model is told the request was interrupted (with the results of the calls that had finished, and which ones had not). At the prompt, press it twice to quit |
| `\` at line end, Alt+Enter | continue the message on a new line (Shift+Enter also works when the terminal sends a distinct key sequence) |
| `/` | open the command menu under the prompt; it narrows as you type, ↑/↓ select, Tab fills in, Enter runs |
| `@` | open the file menu ([attachments](tools.md#attaching-files-with-)) |
| Ctrl+V | paste an image from the clipboard ([pasting images](tools.md#pasting-images)) |
| Ctrl+O | open/close the expanded transcript, including during a running turn |

### Status line

`statusLine` in the [settings](settings.md), in [Claude Code's format](https://code.claude.com/docs/en/statusline), puts a line of your own under the input box:

```json
{ "statusLine": { "type": "command", "command": "~/.harness/statusline.sh" } }
```

The command runs each time the prompt opens, through `sh -c` in the process's working directory and outside the sandbox, like a hook, with JSON on stdin: `session_id`, `transcript_path`, `cwd`, `model` (`id`, `display_name`), `workspace` (`current_dir`, `project_dir`), `version`, `effort`, `context_window` (`context_window_size`, `used_tokens`, `used_percentage`), `cost` (`total_input_tokens`, `total_output_tokens`), `hook_event_name` and `output_style`. The first non-empty trimmed line it prints within 5 seconds is shown, colors included; a command that fails or does not exit in time shows nothing. `padding` is accepted and ignored. The configuration is read once at startup. For example, `jq -r '"\(.model.display_name) · \(.context_window.used_percentage)% context"'`.

## Commands' environment

Each `bash` command runs in a fresh `bash -c` process in the working directory, so `cd`, `export` and `source` last only for that command. Starting one takes a few milliseconds (`/sandbox` shows what the sandbox adds), little next to a model request, so commands are not kept in a long-lived shell: they stay concurrent, a timeout kills exactly the command and what it started, and nothing one command changes leaks into the next, or into another subagent's or desktop task's.

`bash -c` reads no startup files, so at startup the harness runs your login shell once in the background (`$SHELL -l -i -c 'env -0'`, in your home directory and without a terminal) and gives every command the variables it ends up with: the `PATH` that nvm, pyenv, conda or Homebrew set up in `~/.profile`, `~/.bashrc` or `~/.zshrc`, `JAVA_HOME` and the like, also when the harness was not started from such a shell. Only variables that differ from the harness's own environment are applied, and shell-internal ones (`PWD`, `SHLVL`, `PS1`–`PS4`, `TERM`, `HISTFILE`, ...) are skipped. The first command waits for it, at most 5 seconds; if it fails or takes longer, commands run with the harness's own environment and the first one says why. `"shell": {"snapshot": false}` turns it off. MCP and language servers and hooks keep the harness's environment.

Commands inherit the harness's environment, except the credentials the harness itself sends: `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY`, `DEEPSEEK_API_KEY`, and the variables that providers' `api_key` and `headers`, `deepseek.api_key` and MCP servers' `headers` refer to as `${VAR}`. A script in the repository then cannot read them (and, with the network open, send them away). What MCP servers get in their `env` stays, since tools such as `gh` often share it. To give commands one of them anyway:

```json
{ "shell": { "keep_env": ["OPENAI_API_KEY"], "snapshot": true } }
```

## SSH

The `ssh` you run inside a `bash` command is OpenSSH itself, and the harness has no say in it. Each `ssh` in a command sets up a new connection: a key exchange and authentication that take 0.2 s even to the same machine, and seconds to a distant host. OpenSSH can share one connection instead (about 10 ms per command); put this in `~/.ssh/config`:

```
Host *
  ControlMaster auto
  ControlPath ~/.ssh/cm-%C
  ControlPersist 10m
```

The first `ssh` to a host then leaves a master connection running for 10 minutes, and later ones go through its socket. With the [sandbox](permissions.md#sandbox) on Linux, a master that a command starts ends with the command (its PID namespace goes), so start it yourself outside the harness, `ssh -fN myhost` in a terminal, and commands will use it. The socket's directory must not be in `deny_read` (choose a `ControlPath` outside `~/.ssh` if you hide that). Note that commands then reach the host through the socket even with `"network": false`, since that blocks network connections, not Unix sockets.

The built-in `ssh` tool (configured targets under `ssh.targets`, see [settings](settings.md#ssh-targets)) is separate: it runs with fixed OpenSSH options — `-F /dev/null`, `-o ControlMaster=no`, strict host-key checking, no forwarding — so `~/.ssh/config` and a ControlMaster do not apply to it. When a command times out, the harness kills the local `ssh`, not what it started on the remote host; run long remote work under `timeout` there, or as a background command.

## Background commands

`bash` with `run_in_background: true` starts a command that keeps running, such as a dev server, a watcher or a long build, and returns its id (`shell_1`) at once. `bash_output` returns what it printed since the last look (stdout and stderr together, the newest 30000 bytes of it; up to 1 MB is kept) and whether it still runs; `kill_shell` stops it and the processes it started. A foreground `bash` (or `ssh`) call with `yield_time_ms` returns a `shell_id` and the output so far when the time elapses, and a steer message hands a running foreground command to the background the same way; the process, its process group, sandbox, original timeout deadline and resource guard are kept without re-running the command. A command that exits by itself is reported to the model, which then gets a turn if it is idle, like a background subagent's report. Background commands run under the same sandbox and file-change rules as other `bash` commands, at most 8 at once per conversation; when all 8 slots are in use, a command waiting to hand off waits in the `capacity` phase for a free slot (withdrawing the steering message revokes the handoff), while starting a new background command is refused. `/tasks` browses them, `/stop shell_1` stops one, and `/stop` lets you choose one or all of them (the model is told); `/clear`, `/resume`, deleting a desktop task or quitting kills them.

Finite background commands default to `background_kind: "task"`. One-shot mode waits for them and background subagents before exiting; interactive and desktop views distinguish waiting for results from completion. Use `background_kind: "service"` for a dev server or watcher, with an explicit `resource` such as `service:web`; services do not hold task completion and must be checked for readiness separately.

When the next step depends on a result, call `wait_tasks` with `task_ids` (up to 16 distinct shell IDs, subagent IDs or long-lived MCP task IDs such as `mcp_1`, duplicates refused; default: all that run), `mode: "any"` or `"all"` (default), and optional `timeout_ms` (default 300000, kept between 10000 and 600000). It suspends without polling the model and returns statuses and the output of commands that ended; the reports of subagents and MCP task results follow it in the same request. Each result reaches the model once. A timeout, new user message, or interrupted wait leaves background tasks running; stop them explicitly when no longer needed. `bash_output` remains an immediate, incremental output check. Required work must be collected before reporting success. Do not wait on services with it.

Tool results appear as soon as they finish, paired by call ID, while the model receives one complete batch in call order. Each tool declares its access: read-only tools and read-only commands (`WorkspaceRead`) overlap with each other and with file edits, file changes (`File`) serialize only on the same file, and unknown mutating tools and commands (`Workspace`) serialize on the workspace; `Startup` protects shared startup directories and `Resource` serializes a named resource such as `ssh:build` (for an `ssh` tool target) or `service:web`. A background command retains its resource guard until it exits or is stopped; a command or file change that has waited about one second for something a background command holds is refused with the resource, its owner and the background `shell_id`, and the model is told to do independent work, wait with `wait_tasks`, or stop it with `kill_shell` (or restart a server as a `service` with its own `resource`), rather than hang for as long as the command runs. Cancelling a waiter revokes its place in line. Set `resource` only for work that can safely overlap the workspace; commands using the same resource serialize. No command dependencies are inferred; subagents that change files at once can be kept apart with [worktree isolation](agent.md#worktree-isolation): each working directory is a workspace of its own, so a subagent in its worktree runs commands and changes files beside the main agent and other worktrees, waiting only when it changes a file of the main checkout or calls an MCP tool that may change things (a server is the whole process's). Worktrees share the repository's `.git`, so git commands run at once in several of them can meet a lock file.

A background subagent's report, a background command's exit and a message from you all reach the model through the same inbox; [Runtime and scheduling](#runtime-and-scheduling) describes the runtime that coordinates them.

## Runtime and scheduling

The runtime keeps three lifecycles apart: a conversation advances through model requests and history, tasks execute tools and processes, and the workspace scheduler owns resource exclusion. A user message, a parent agent's message or another session talks to the agent through its runtime, not directly to a tool or process. See [docs/architecture-runtime.md](architecture-runtime.md) for the full model and [docs/p2-runtime-roadmap.md](p2-runtime-roadmap.md) for the long-term plan.

The activity menu can cancel individual foreground calls. The trajectory panel shows queue, execution, resource, handoff and message response times. Session metrics include tool time plus hook, permission, capacity-wait, dependency-wait, steering-handoff and worktree-setup times. SDK clients can use `runtimeEvents()`, `api.runtimeTasks()`, `api.cancelRuntimeTask()`, `api.waitRuntimeTasks()` and `api.runtimeMetrics()`.

The Web and desktop servers save task state, events and metrics in SQLite. After a crash, reopen the conversation and use the activity menu to review interruptions, inspect output, stop a verified local Bash command or adopt it with its original process and timeout. Recovery never replays tool input or grants pending approvals. Check remote SSH and MCP effects before retrying. Output may contain sensitive data. The server keeps up to 64 MiB per command under `~/.harness/runtime-processes` and sweeps inactive logs older than seven days on startup. SDK clients can use `api.recoverRuntimeTask()` and `api.runtimeOutput()`.

- **Messages**: `queue` waits for the current work to reach a natural boundary (after the tool batch or reply); `steer` requests a boundary now (a foreground command moves to the background with its `shell_id`, a script stops at that command, an unfinished model request is given up after a one-second grace and sent again with the message); `stop` cancels the current turn, terminates foreground process groups, repairs the history and keeps unread queued messages. A steered script stops accepting new nested calls, gives the script thread up to 500 ms to exit and collects the results or handles of admitted calls. Background commands and background subagents are not killed by a turn stop; stop them explicitly. Messages not yet read can be withdrawn.
- **Tool dispatch**: every call is registered, then runs `PreToolUse` hooks, permission checks, resource admission, execution and `PostToolUse` hooks; results return in the model's call order while finished calls stream out immediately. Independent tools in one batch progress in parallel; a call waiting for permission, a resource or a slow hook does not block unrelated calls; consecutive edits to the same file keep the model's order (top-level calls, nested script calls in script submission order, and `office` `run`/`pack` output paths all claim the file before hooks and permission). A steer that arrives during post-execution hooks (`PostToolUse`, `PostToolUseFailure`, `PermissionDenied`, `PostToolBatch`, phase `post_hook`) skips the hook, keeps the executed result and appends a note saying the hook was skipped. Hook boundaries and pre-execution admission have no 350 ms grace period: a steer takes effect at once, and withdrawing it afterwards does not restore a skipped hook. Waiting before execution is revocable (not-started calls return a cancellation result without running). Later file writes in the batch wait for preceding scripts to finish declaring their targets. Reads can proceed.
- **Interruption policy**: tools declare `Cancel` (read, grep, glob, web, read-only MCP, deepseek: stop waiting and return an interruption result), `Cooperate` (bash, ssh, code, agent, wait, ask_user_question: yield at a safe boundary while keeping the process or child alive) or `Finish` (edit, write, side-effecting MCP: finish the started operation before returning). A call that has not started is simply withdrawn.
- **Processes**: Bash and SSH share one process lifecycle. A foreground process can be handed to the background by `yield_time_ms` or a steer, keeping the same process group, output capture, sandbox, timeout deadline and resource guard — never re-run and never given a new timeout. Each conversation has 8 background slots; when full, a handoff waits in `capacity` for a free slot and re-requests it (a withdrawn steer cancels the handoff), while starting a new background command is refused. Background output keeps the newest 1 MB in memory and spills the full log to a private file (up to 64 MB); the newest 16 finished commands are kept. A natural exit triggers a runtime change immediately, and stopping a command or `mcp_N` for the user wakes an idle task; `wait_tasks` accepts `shell_N`, subagents and `mcp_N`.
- **MCP tasks**: only a tool whose server sets `readOnlyHint: true` counts as read-only; missing annotations count as writes. Read-only calls can be cancelled: abandoning a request sends `notifications/cancelled`, and a read-only server task sends `tasks/cancel` when abandoned. A long-running write returned as an MCP server task is hosted by the conversation as `mcp_N`: it polls `tasks/get`, keeps its resource guard and is listed in `runtime.tasks`, `/api/runtime/resources` and the desktop activity menu; `wait_tasks` waits for it, and `POST /api/tasks/{id}/processes/{shell_id}/stop` (or the menu) requests cancellation. Acknowledgement leaves the task in `cancelling`. A failed status check shows `unknown` and retries with backoff. The write lease stays in place until the server reports a terminal state. An admitted script write that outlives its caller continues as a managed task without being submitted again.
- **Resources**: access classes are `Concurrent`, `WorkspaceRead` (read-only commands and readers; overlap with each other and file edits), `File` (same file serial, different files parallel), `Workspace` (exclusive for unknown mutations), `Resource` (named resource serial) and `Startup` (shared startup directory). Claims are atomic; the queue is fair among conflicting requests; cancelling a waiter revokes its ticket. A waiter blocked by a background owner gets an explicit conflict error after about one second naming the resource, owner and `shell_id`, with suggestions (`wait_tasks`, `kill_shell`, do independent work) instead of waiting for the command to finish. Each worktree is a workspace of its own; worktrees still share `.git`.
- **Runtime API/SDK**: a task summary carries `runtime.calls` (`phase` is one of `preparing`, `permission`, `resource`, `running`, `finishing`, `capacity`, `waiting`, `post_hook`, plus `elapsed_ms`, `reason`, resource owner/holder/queue state or waiting task ids), `runtime.processes`, `runtime.tasks` (MCP tasks), `runtime.agents` (live subagent runtimes with their `wait`) and `wait` (the highest-priority wait reason, with ties going to the earliest call); `queued` lists unread messages with their delivery mode. Every entry carries its identity (`session`, `task`, `agent`, `agent_type`; a subagent's `task` is its parent task's numeric id). `POST /api/tasks/{id}/messages` accepts `delivery`, `/messages/{message}/withdraw` takes an unread message back, `/processes/{shell_id}/stop` stops a background command or `mcp_N`, and `GET /api/runtime/resources` returns `{entries, tasks}` for the scheduler and all running MCP tasks. The SSE stream also sends live `runtime` and `status` events (with `wait` and `runtime`). The SDK exposes `send(..., delivery)`, `withdraw`, `stopProcess`, `resources()`, `cancel`, `RuntimeIdentity`/`RuntimeSnapshot`/`RuntimeWait`/`RuntimeMcpTask`/`RuntimeAgent`/`RuntimeResources`/`Delivery`; the desktop app's activity menu (including MCP tasks) and wait reasons are driven by this snapshot.
- **Known limits**: unknown mutating commands still hold the workspace and may conflict with later edits (now reported quickly); already-started external writes (MCP, remote SSH) may still need to finish; `tasks/cancel` is cooperative; dynamic script targets can delay later file writes; background capacity can require stopping a process; model requests stay serial per session; one turn still produces a complete result for every tool call (tools may return a handle or interruption result early).

## Large outputs

A direct `read` previews 700 lines or about 50 kB by default (2,000 lines inside `code`). Set `offset` and `limit` for a specific range. An explicit limit allows up to about 256 kB. Output too large to return whole (over 24,000 bytes per stream from `bash`, or 24,000 from `grep` and `glob`, 36,000 from `code`, 30,000 from `lsp`, 100,000 from an MCP tool, a subagent's report over its limit) is not just cut off: the model gets its first two thirds and its last third, so the end of a build or a test run is still there, with a note between them naming a file that holds all of it (`$TMPDIR/harness-<uid>/tool-output/`, readable by you only, up to 64 MB each, removed after a week). The model can then `read` or `grep` that file for the part it needs. `bash` writes the file while the command runs, keeping only the start and end in memory; stdout and stderr each get their own.
