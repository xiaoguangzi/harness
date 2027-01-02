# Source layout

A guide to the tree, module by module. Build and test commands are in [AGENTS.md](../AGENTS.md).

- `apps/desktop/` — Electron main process: windows, workspace lifecycle, dock menu, notifications, background and sleep, git and chat-folder helpers; `apps/web/` — React UI (conversation, workspace panel, capabilities, settings, trajectory); `packages/sdk/` — shared TypeScript types and the HTTP/SSE client; `apps/web/src/runtime.ts` maps runtime phases to wait reasons
- `crates/server/src/storage.rs` — SQLite desktop session backend (`~/.harness/data.db`); `storage/runtime.rs` and `storage/media.rs` keep runtime state and attachments

## `crates/core`

- `crates/core/src/runtime/` — per-conversation runtime
  - `mod.rs` — task registration, phases, live snapshot independent of the agent lock, same-file batch dependencies and steer boundary waits
  - `dispatcher.rs` — admission, resource acquisition, interrupt policy (`OnSteer`) and pre-execution cancellation
  - `executor.rs` — the subagent concurrency limit (8 per conversation)
  - `process.rs` — one process lifetime for Bash and SSH: timeout, process group, sandbox, resource guard, yield and background handoff
  - `manager.rs`, `manager/recovery.rs` — runtime task manager and crash recovery; `store.rs` persists runtime state, `supervisor.rs` the detached command supervisor
  - `script.rs` — an admitted `code` script's nested calls; `task.rs`, `wait.rs`, `metrics.rs` — task records, waiting (`wait_tasks`), and the session metrics `/usage`-style panels read
- `crates/workspace/src/` — local workspace
  - `scheduling.rs` — shared workspace, file and named-resource scheduler: atomic claims, fair queue, background conflict feedback and cancellation
  - `workdir.rs` — a subagent's own working directory (its worktree), against which the tools resolve paths
  - `spill.rs` — output too large to return: its start and end for the model, all of it in a file
  - `files.rs` — workspace file access, `watch.rs` — file watching for the desktop; `runtime.rs` — SSH targets and remote execution; `terminal.rs` — the interactive terminal
  - `documents/` — the document/Office engine behind the workspace panel and the document tools: open documents and their leases (`mod.rs`, `leases.rs`), drafts, transactions and operation logs (`drafts.rs`, `txn.rs`, `oplog.rs`, `office_ops.rs`), OOXML validation (`docx_validate.rs`, `xlsx_validate.rs`, `ppt_validate.rs`), capability switches (`capabilities.rs`, `rollout.rs`, `p5.rs`), packaging and zip guards (`zip_guard.rs`)
- `crates/server/src/main.rs` — startup: settings, `harness plugin`, `harness provider`, `harness chrome`, `harness office`, `harness mcp` and `--check-plugins`, the sandbox, then what `setup.rs` builds; then the CLI or desktop API server
- `crates/core/src/setup.rs` — what a conversation is built from: the plugins with their skills, agents, hooks, MCP and language servers (rebuilt by `/reload-plugins`), the user's MCP servers, the tool set and system prompt; `--check-plugins`; background auto-updates
- `crates/core/src/util.rs` — small shared helpers: where `~/.harness` is, `${VAR}` expansion, JSON merging, shortening text and durations, random tokens
- `crates/core/src/settings.rs` — the settings file: its location, `--settings`, parsing into each section, editing it in place, `--bare` stripping
- `crates/core/src/temp_gc.rs` — reaping stale temporary directories, including test scratch dirs
- `crates/core/src/protocol.rs` — the event and SSE payload types shared by the CLI and desktop API
- `crates/server/src/cli/` — terminal front end: startup and the REPL loop (`mod.rs`), one-shot mode (`one_shot.rs`), the options and what a typed line means (`parse.rs`), running a turn with the input box under it (`turn.rs`), picking, resuming (showing their end again) and saving conversations (`sessions.rs`), what commands print line by line (`print.rs`), `--output-format json` / `stream-json` (`json.rs`), `!command`, `/btw`, `/copy` and `/export` (`actions.rs`), asking about tool calls (`approve.rs`), model question panels (`question.rs`), the status line (`status_line.rs`), `/rewind` (`rewind.rs`), the keyboard panels slash commands open (`dialog.rs`), what each bare command shows in one and running commands beside a turn (`commands.rs`), the `/model` panel for models and effort (`model.rs`), the shared stdout handle that keeps the spinner and input box drawn under the output (`output.rs`), showing a turn as it runs (`terminal.rs`), how tool calls and their results are shown (`calls.rs`), retained tool results (`tool_output.rs`), the searchable expanded conversation (`transcript.rs`), the input box while a turn runs: its text, rendering and queued messages (`input.rs`), the keys read during a turn: Esc and editing the input box (`keys.rs`), a file change as a numbered diff under its call (`diff.rs`), streaming Markdown rendering (`markdown.rs`), display-width helpers (`text.rs`), the named colors and styles it paints with (`style.rs`), the menu under the prompt: commands, project file search (`menu.rs`), shared viewport and native scrollback (`screen.rs`), prompt input, menu keys, completion, history, multi-line input, Ctrl+V and Esc Esc (`repl.rs`), reading an image or copied files from the clipboard (`clipboard.rs`)
- `crates/server/src/web/` — desktop local API: axum JSON/SSE server (`mod.rs`), background tasks and their event logs (`tasks.rs`, `tasks/log.rs`, `tasks/replay.rs`), runtime endpoints (`runtime.rs`), workspace files, documents, artifacts, browser and terminal (`workspace.rs`, `artifacts.rs`, `browser.rs`), sessions and projects (`sessions.rs`), search over past conversations (`history.rs`), viewing memories and importing earlier ones (`memory.rs`), capabilities and extensions (`library.rs`), plugins (`plugins.rs`), schedules (`schedules.rs`), Office editing (`office_edit.rs`); the standalone browser UI was removed
- `crates/server/src/office_mcp.rs` — the `harness office-mcp` stdio server; `oauth_callback.rs` — loopback callback for MCP OAuth logins
- `crates/core/src/agent/` — agent loop: request → run tools → send results → repeat until `end_turn`, with the hooks around a turn and the repairs after a failed or cancelled one (`mod.rs`)
  - `calls.rs` — one response's tool calls: PreToolUse hooks, permissions, concurrent admission/execution, PostToolUse hooks, the results in call order; `calls/consultation.rs` — the native advisor tool
  - `inbox.rs` — the inbox that hands the model what arrives meanwhile: user messages (queue/steer), background subagent reports and wakeups
  - `steer.rs` — messages sent while the agent works: how the model is told, how long they wait at most, and the reminder when it does not reply
  - `deferred.rs` — deferring MCP and Chrome tools behind `tool_search` once their definitions would fill a tenth of the context, and telling the model their names
  - `usage.rs` — the per-model token counts `/usage` shows, shared with the subagents
  - `compact/` — compaction: when to compact and swapping the history (`mod.rs`), the summarization request (`summary.rs`), what replaces the conversation (`handoff.rs`), token estimates (`size.rs`), the summary plan (`plan.rs`), installing the compacted history (`install.rs`)
  - `fold.rs` — folding repeated tool results and shortening old session snapshots
- `crates/core/src/llm/` — LLM gateways
  - `config.rs` — providers from the settings and environment, model spec resolution, per-provider/model settings, `${VAR}` expansion
  - `manage.rs` — `harness provider` and `/provider …`: adding and removing providers and listed models, syncing those from a gateway's model list, the default model, by editing the settings
  - `anthropic.rs` — Messages API backend (SSE into content blocks, thinking, prompt caching, refusal fallbacks, deferred tools, eager input streaming)
  - `openai.rs` — Responses API backend (history ⇄ input/output item conversion, reasoning replay)
  - `openai_chat.rs` — Chat Completions backend (tool messages, `image_url`, `reasoning_content` replay)
  - `advisor.rs` — advisor settings and outcomes. The native tool lives in `agent/calls/consultation.rs`
  - `http.rs` — POST (gzip-compressed where that is on), SSE reader; marks the failures (a dropped connection, an overload, a retryable status) after which `llm::Client` sends the request again, and how long to wait
  - `trace.rs` — request diagnostics for the trajectory and runtime events
- `crates/core/src/memory.rs` — [memory](agent.md#memory): the files, the list in the prompt, the `memory_*` tools and the tidy prompt
- `crates/core/src/prompt/` — system prompts: the main agent's template (`system.md`) with its tools, environment, `AGENTS.md` and memories, and subagents' (`mod.rs`); `instructions.rs` loads project notes; what `/init` asks for (`init.md`)
- `crates/core/src/session/` — saved conversations: the session files, `--continue` / `--resume` flags (`mod.rs`)
  - `checkpoint.rs` — checkpoints for `/rewind`: the files `edit` and `write` change, kept as they were before each prompt, saved with the session; restoring them
- `crates/core/src/mentions.rs` — `@path` parsing and expansion into attachment blocks; pasted images' blocks
- `crates/core/src/security/` — what limits the model's tool calls
  - `permissions.rs` — permissions: the settings' rules, the modes, which calls run, ask or are refused, and asking through the frontend
  - `shell.rs` — reading a `bash` command for the rules: splitting a compound one, stripping wrappers, telling the commands that only read
  - `sandbox.rs` — the OS sandbox: config, the Seatbelt profile and bwrap arguments, the path rules `read`, `edit` and `write` check
- `crates/core/src/subagent/` — subagent definitions (`explore`, `general-purpose`, `fork`, custom files), permissions, the `agent`, `message_agent`, `stop_agent` tools and session orchestration (`mod.rs`)
  - `worktree.rs` — git worktrees for subagents and sessions, their settings, confinement, making, settling and removing
  - `worktree/allocator.rs` — automatic isolation (`auto_isolation`, `auto_limit`, `timeout_ms`), the prospective-writer conflict signal, quota and fallback to the main checkout
  - `runtime.rs` — a conversation's subagents: foreground and background runs, follow-ups, stopping, reports to the parent's inbox, saving with the conversation
- `crates/core/src/extensions/` — what the settings and the plugins they enable add
  - `mcp.rs` — MCP client: server configs, connections, `mcp__*` tool adapters, MCP tasks, approval modes
  - `mcp/oauth.rs` — OAuth discovery, PKCE login, grant storage and refresh
  - `lsp.rs` — LSP client for plugins' language servers: configs, starting them on demand, JSON-RPC over stdio, diagnostics; the `lsp` tool
  - `hooks.rs` — hooks: the settings' `hooks` section, matchers, Claude Code tool names, running the commands (through `sh` or directly), prompt/agent hooks, and reading their answers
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
  - `bash.rs` — run a command via `bash -c` (timeout, `yield_time_ms` and background handoff through `runtime/process.rs`, large output saved through `spill.rs`); it does not refuse commands because they read or write files itself — `write`/`edit` are simply the recommended way to change files, and a worktree subagent's `bash` cannot `cd` or `git -C` into the main checkout
  - `code/` — the `code` tool (code mode): the tool and its callable set, timeouts, results with the calls' images (`mod.rs`); the persistent QuickJS context on its own thread (`engine.rs`); what scripts see: `tools`, `$`, the short forms, `showMedia` and `print` (`prelude.js`); TypeScript signatures from the tools' schemas (`signature.rs`); top-level `let`/`const` made `var` (`rewrite.rs`)
  - `read.rs` — read a text file with line numbers (`offset` / `limit` paging), an Office document extracted to text, or an image/PDF for the model to view (PDF text fallback with `pdftotext`)
  - `office.rs` — native OOXML extraction for docx/xlsx/pptx (tables, formulas and cached values, dates, charts, notes, comments), legacy/OpenDocument conversion through LibreOffice, and PDF text extraction
  - `office_author/` — built-in `office` authoring, runtime management, LibreOffice formula recalculation, layout/OOXML verification, and visual contact-sheet rendering (also exposed via `harness office-mcp`)
  - `documents.rs` — the document tools (`doc_*`) behind the workspace panel's Office editing
  - `edit.rs` — replace an exact, unique string in a file (or every occurrence with `replace_all`), so a change costs as much as the change; unique local edits can match directly, and edits to one file from one response apply in order
  - `write.rs` — create or overwrite a file atomically (temporary file and rename); an existing file must have been read in full first and be unchanged since
  - `question.rs` — `ask_user_question`: validated choices and answers, routed to the conversation frontend
  - `wait.rs` — wait for one or several background commands, subagents or MCP tasks
  - `fork.rs` — the `fork_session` tool: copy the current conversation or a saved session into a new independent one
  - `snapshot.rs` — the login shell's environment, captured once at startup for the model's commands
  - `shells.rs` — background commands (`bash` `run_in_background`): each conversation's 8-slot set, output buffers, the `bash_output` and `kill_shell` tools, exit reports to the inbox
  - `grep.rs` — regex search via ripgrep (PCRE2, honours `.gitignore`, `files_with_matches` / `content` / `count` modes)
  - `glob.rs` — find files by glob pattern via ripgrep (same `.gitignore` and sandbox rules as `grep`; `{a,b}` alternatives; newest first, at most `head_limit`, default 100)
  - `tool_search.rs` — `tool_search`: loads deferred tools by name, server prefix or keywords, answering with `tool_reference` blocks
  - `web_fetch.rs` — `web_fetch`: a public web page as Markdown (htmd), same-site redirects only, the rest spilled
  - `deepseek.rs` — `deepseek_search` and `deepseek_fetch` over DeepSeek's Search & Fetch API
  - `media.rs` — image/PDF attachment blocks and their limits; `file_focus.rs` — which files the model is working on; `mode.rs` — the conversation's permission mode as the model sees it
  - `install_skill.rs` — `install_skill`: download one skill from a public GitHub repository into `~/.harness/skills`
  - `ssh.rs` — the `ssh` tool for configured targets
- `crates/core/src/subagent` also registers the `session_*` orchestration tools for the desktop app (`crates/server/src/web/mod.rs`), not in the CLI

On the official Anthropic API, tools are declared with `eager_input_streaming`, so large inputs (such as file contents for `write`) stream as they are generated. The API then no longer validates tool input, so each built-in tool parses its input into a strict struct (unknown fields rejected), and a call whose streamed JSON does not parse is not run: the model gets an `INVALID_JSON` error result instead. MCP tools keep input buffering on, so the API validates their input against the server-provided schema.

Models trained on Claude Code's transcripts (GLM, for one) often call the tools with its parameter names, which those strict structs would refuse. So before hooks, permission rules and the tool see a call, the names the tool knows are taken as its own: the file tools' `file_path` as `path`, `grep`'s `-i` as `case_insensitive` and `-A` / `-B` / `-C` as `context` (the most asked for), `bash`'s `timeout` as `timeout_ms`, `bash_output`'s `bash_id` as `shell_id`, `agent`'s `subagent_type` as `agent_type`. `grep`'s `-n` and `bash`'s `description` are dropped, and a boolean or integer given as a string (`"true"`, `"80"`) counts as one. The conversation keeps the call as the model made it.

## Adding a tool

Implement `tools::Tool` (name, description, JSON schema, async `run`; `normalize_input` when the Claude Code tool names its parameters differently) and register it in `ToolRegistry::with_defaults` (`crates/core/src/tools/mod.rs`). Give it an access class and an interrupt policy in the same place, and update [tools.md](tools.md) and [permissions.md](permissions.md) if its behaviour is user-visible.
