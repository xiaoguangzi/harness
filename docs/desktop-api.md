# Desktop local API

The desktop app starts `harness --desktop`, which serves the JSON/SSE API below on an ephemeral loopback port and prints a handshake line (`url`, `token`, `workspace_id`) on stdout. The Electron renderer talks to it through its own `app://harness` origin. The standalone browser UI and `--web` mode were removed; use the desktop app.

The server starts even without a usable provider, so the first model can be configured in the app. The API can run commands, so it is guarded: every API request needs the token printed in the handshake (`Authorization: Bearer …`), requests must carry the `app://harness` origin, and state-changing requests need an `X-Harness` header. The settings file the app saves is readable by its owner only (`data.db` is created with owner-only permissions too). Tasks use the CLI-compatible system prompt, tools and permission rules; unless `desktop.full_access` is set, Bash and SSH calls ask first.

## Endpoints

### Server, settings and models

| Endpoint | |
|---|---|
| `GET /api/info` | active providers, the configured providers (enabled or not), the settings file, agents, skills, MCP status, extension state |
| `POST /api/config` `{text}` | validate and save the settings file; providers and the model client apply immediately, MCP servers and the sandbox at the next start |
| `POST/PUT /api/providers` `{…}`, `DELETE /api/providers` `{provider}` | POST creates a gateway, PUT edits an existing local entry (protocol, URL, auth, key, headers), DELETE removes its local settings, listed models and model selections; the name stays fixed on edit |
| `POST /api/providers/enabled` `{provider, enabled}` | enable or disable a configured provider, keeping its settings and models; disabling the last one keeps the server up |
| `POST /api/providers/models` | list the models a gateway offers (for the add-model form; there is no sync) |
| `POST /api/providers/reload` | rebuild the providers and model client from the settings |
| `POST /api/models` `{…}`, `DELETE /api/models` | add or remove a model on a provider (context window, output limit, thinking, multimodal support) |
| `POST /api/models/default`, `/api/models/title`, `/api/models/advisor` | choose the default model, the auto-naming model and the advisor model |
| `POST /api/deepseek` `{api_key}` | save the DeepSeek web-tools key |
| `POST /api/chrome` `{task?, args?}` | connection status of the Chrome extension, optionally for one task |

### Extensions (skills, MCP, plugins)

| Endpoint | |
|---|---|
| `GET/PUT /api/extensions` | the desktop capability switches and plugin/skill/MCP enablement state |
| `POST /api/extensions/reload` | re-read the settings and rebuild skills, commands, agents, plugins and MCP servers, then refresh live tasks; returns `{info, tasks_refreshed, tasks_busy}` |
| `POST /api/extensions/switch` | change a capability switch |
| `POST /api/extensions/skills` | add a standalone `SKILL.md` to `~/.harness/skills` |
| `GET/PUT /api/mcp-servers` | list / save user `mcpServers` |
| `POST /api/mcp-servers/import` | import servers from a Claude-compatible configuration |
| `DELETE /api/mcp-servers/{name}` | remove a server |
| `GET /api/plugins`, `GET /api/plugins/details?id=…`, `GET /api/plugins/marketplaces`, `GET /api/plugins/available` | the installed plugins in detail (what each adds or why it failed, its settings with whether they are answered — a sensitive answer's value never leaves), one plugin's detail fetched from its marketplace, the marketplaces, and what each marketplace offers |
| `POST /api/plugins/install` `{id, options?, secrets?}`, `/uninstall` `{id, keep_data?}`, `/enable` and `/disable` `{id, enabled}`, `/configure` `{id, options?, secrets?}`, `/update`; `POST /api/plugins/marketplaces/add` `{source, auto_update?}`, `/remove` `{name}` | what `harness plugin …` does, for the desktop app and the browser console: `options` and `secrets` answer a plugin's `userConfig` instead of the CLI asking, and the sensitive answers go to `~/.harness/plugins/secrets.json`. The UI calls `POST /api/extensions/reload` after a change, so plugins, skills and MCP servers take effect live (the sandbox and user MCP servers still need a restart) |

### Tools and tasks

| Endpoint | |
|---|---|
| `GET /api/tools`, `POST /api/tools/{name}` `{input}` | list / call tools |
| `GET/POST /api/tasks` `{prompt, agent?, model?, effort?, subagent_model?, title?, worktree?, isolation?, project_id?, orchestrator?, browser_mode?, images?}` | list / create tasks (`worktree: true` creates one for the task; `isolation` is `worktree`, `current` or `none`); task summaries include `queued` messages (with `delivery`), `wait`, and a live `runtime` snapshot (`calls` with phase, `elapsed_ms`, reason, resource owner/holder/queue state or waiting tasks, `processes`, running long-lived MCP `tasks`, and live subagent `agents` with their own runtime and wait) |
| `GET /api/tasks/{id}`, `DELETE /api/tasks/{id}` | one task summary, or delete the task and its saved conversation |
| `POST /api/tasks/{id}/fork`, `POST /api/sessions/{id}/fork` | copy an idle task or a saved conversation into a new idle task (also saved as a session), returning the new task summary; an optional `{"turn": n}` (zero-based user prompt) keeps only the messages through the reply to that prompt |
| `POST /api/tasks/{id}/messages` `{prompt, images?, delivery?}`, `/messages/{message}/withdraw`, `/processes/{shell_id}/stop`, `/model` `{model}`, `/effort` `{effort}`, `/subagent-model` `{model}`, `/cancel` | drive a task; `delivery` is `steer` (default, requests a boundary now) or `queue` (waits for a natural boundary); `withdraw` takes back an unread message; `/processes/{shell_id}/stop` stops one background command (`shell_N`) or long-lived MCP task (`mcp_N`), and a user stop wakes an idle task for the model; `/cancel` stops the current turn (background commands stay until stopped); `/effort` and `/subagent-model` set the session's effort and subagent model like the CLI's `/model` does (`null` restores the configuration) |
| `POST /api/tasks/{id}/mode` `{mode}`, `GET /api/tasks/{id}/permissions` | set the task's [permission mode](permissions.md), or list its rules and mode |
| `POST /api/tasks/{id}/permissions/{question}` `{answer, message?}` | answer a `permission` event (`allow`, `always`, `deny`) |
| `POST /api/tasks/{id}/questions/{question}` `{status, index?, text?}` | answer a `user_question` event: `selected` with a zero-based index, `custom` with text, or `cancelled`; completion emits `user_question_answered` with `status` (`selected`, `custom`, `cancelled`, or `dropped` when the call went away) and, except for `dropped`, the `answer` |
| `POST /api/tasks/{id}/browser` | select the browser mode for the task (built-in browser or Chrome) |
| `GET /api/tasks/{id}/events` | server-sent events: the task's log replayed, then live (resumes via `Last-Event-ID`); a `reset` event means what came before no longer shows (after a rewind); `context` events carry `used_tokens`, `context_window_size` and `used_percentage`; `queue` events carry the unread message count, `waiting` marks a task waiting for input, `waiting_tasks` names tasks a `wait_tasks` call is waiting for, and `request_progress` reports model request phases; `runtime` events push live `{runtime, wait}` snapshots (live-only, not replayed), and `status` events carry `{status, model, active, started, elapsed, wait, runtime}` immediately when the wait reason or activity changes |
| `GET /api/tasks/{id}/checkpoints`, `POST /api/tasks/{id}/rewind` `{message, code, conversation}` | the prompts a task can go back to before, and going back ([rewinding](agent.md#rewinding)) |

### Runtime

| Endpoint | |
|---|---|
| `GET /api/tasks/{id}/runtime`, `/runtime/events?after={seq}`, `/runtime/metrics` | [Runtime v1](architecture-runtime.md) task snapshot, replayable event stream and session metrics |
| `POST /api/tasks/{id}/runtime/{task_id}/cancel`, `/runtime/wait` | cancel one call or wait for `{task_ids, mode?, timeout_ms?}`. A timeout leaves the tasks running |
| `POST /api/tasks/{id}/runtime/recover`, `GET /api/tasks/{id}/runtime/{task_id}/output` | use `{task_id, action}` to adopt a verified local command (`adopt`) or mark a recovery notice as reviewed (`acknowledge`), and read command output on demand |
| `GET /api/runtime/resources` | cross-session scheduler view `{entries, tasks}`: held/queued resource claims (`resources`, `owner`, `session`, `task`, `agent`, `agent_type`, `background`, `running`), plus all running long-lived MCP tasks across active conversations and subagent runtimes |

### Subagents

| Endpoint | |
|---|---|
| `GET /api/tasks/{id}/subagents`, `GET /api/tasks/{id}/subagents/{agent_id}`, `POST /api/tasks/{id}/subagents/{agent_id}/stop` | list / show one with its transcript / stop the task's subagents; lists include subagents saved with the conversation, and live ones carry their `runtime` snapshot |

### Sessions, projects and history

| Endpoint | |
|---|---|
| `GET /api/sessions`, `POST /api/sessions/{id}/resume`, `DELETE /api/sessions/{id}` | this directory's saved desktop conversations (SQLite `~/.harness/data.db` — not the CLI's JSONL sessions), going on with one in a task, and deleting one |
| `GET /api/sessions/all`, `POST /api/sessions/{id}/archive`, `/title`, `/auto-title` | all sessions across projects, archiving a session, setting its title, or asking the auto-naming model |
| `GET /api/sessions/{id}/trajectory`, `/trajectory/export` | the trajectory panel's data for a session, and exporting it |
| `GET /api/sessions/projects`, `POST /api/sessions/{id}/project` `{project_id}` | sessions grouped by `project_id` (unassigned ones under `null`), and assigning one to a project or clearing it with `project_id: null`; returns the updated session with its `project_id` |
| `GET /api/sessions/overview` | the project overview: sessions grouped by `project_id`, each with its `status`, `waiting_on_user` and `last_text` (stored conversations without a live task are listed as idle), and per-group `running` / `waiting_on_user` counts |
| `POST /api/history` `{project_id, …}` | full-text search over the visible text of the project's unarchived conversations (also handles short Chinese phrases); the model's `session_search` and `history_read` tools use the same index |
| `GET/POST /api/schedules`, `PUT/DELETE /api/schedules/{id}` | workspace schedules: list, create, update, delete |

### Memory

| Endpoint | |
|---|---|
| `GET/PUT /api/memory` | list the user and repository memories, or create/update one (conflicts are reported with HTTP 409) |
| `POST /api/memory/delete` | delete a memory |
| `POST /api/memory/enabled` | switch memory on or off for new conversations |

### Workspace (per-workspace namespace)

Routes for the one workspace the server was started in, under `/api/workspaces/{workspace_id}/` (the id is the one in the handshake; no request can name another root):

| Endpoint | |
|---|---|
| `GET /files`, `/files/stat`, `/files/content` (`PUT` saves), `/files/download`, `GET /files/diff`, `POST /files/search`, `/files/upload`, `/files/move` | browse, read, write, download, diff, search, upload and move workspace files |
| `GET/PUT /files/office-edit`, `/files/docx-edit` | read and write Office files through the editor backend |
| `GET /documents`, `/documents/drafts`, `/documents/inspect`, `/documents/diagnose`, `/documents/xlsx-view`, `/documents/docx-view`, `/documents/switches`, `/documents/status` | open a document session, drafts, inspection, diagnostics, spreadsheet/document views, feature switches and runtime status |
| `POST /documents/{doc}/inspect`, `/txn`, `/prepare`, `/commit`, `/reject`, `/undo`, `/undo-last`, `/backend`, `/rollback`, `/ops`, `/save`, `/reload`, `/resolve`, `/discard`, `/close`, `/restore`, `/lease`; `POST /documents/rollback` | document session transactions, saves, undo, rollback, leases and lifecycle |
| `GET /artifacts`, `POST /artifacts` (publish), `GET /artifacts/{id}/verify`, `GET /artifacts/revisions`, `POST /artifacts/{id}/save-as` | versioned local artifacts: list, publish, verify, revisions and save-as |
| `GET /changes`, `/project-changes` | file changes tracked for a task or the project |
| `GET /events` | the workspace's server-sent events (file watches and task activity) |
| `GET /browser`, `GET /terminal` | browser panel RPC and the interactive terminal stream |

## Security

- Every `/api/` request must carry the `Authorization: Bearer <token>` from the handshake (checked for all routes).
- Every request must carry `Origin: app://harness`.
- Every non-`GET` request must carry the `X-Harness` header.
- The settings file and `data.db` are written owner-readable only; plugin secrets live in a separate owner-only file.
