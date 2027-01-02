# Agent behaviour

Compaction, sessions, memory, project notes, skills, subagents and worktrees.

## Compaction

Compaction takes two steps. To generate a summary, harness reuses the last successful request's system prompt, ordered tool definitions, reasoning effort along with the conversation key and history to summarize, and appends the summary instruction as one more message. Memories saved since, reloaded tools or settings, the end of a browser turn and the desktop unloading a finished task leave that prefix as it was. Manual `/compact [focus]`, automatic compaction and `/btw` all work this way. Switching models invalidates the snapshot. If the model writes no usable summary (it calls a tool, or runs out of output), it is asked once more on the same prefix. With nothing new since the last compaction, `/compact` sends no request. On resume without a live snapshot, the current tools and permissions determine the request. Cache reuse also depends on routing and expiry.

Automatic compaction starts when estimated input reaches the context window less `max_tokens` and a 5% margin, with a minimum threshold of half the window. With 64k output tokens reserved, this is about 179k for a 256k window or 886k for 1M. Tools still run. A new successful plain text result of at least 2 KiB from `read`, `grep`, `glob`, `code` or `bash` may refer to identical text or a numbered excerpt in the previous 32 messages (`read` and `code` results are folded into numbered excerpts, any tool's identical plain output is folded). Approaching the threshold never rewrites earlier results.

At the automatic window threshold, Harness targets about 10% of the window for recent messages, subject to available space and complete tool groups. It uses measured usage to calibrate message sizes and keeps tool calls with their results and folded references. The summary request reuses the original prefix up to the cut. The first continuation rebuilds the changed history. Read and edit ranges take priority when reattaching file excerpts. Manual compaction and emergency window recovery still use the full history.

If the gateway reports overflow before the estimate reaches the threshold, harness tries to compact existing history and resend once. Only after the summary request itself overflows does it shorten large successful outputs on a disposable copy, starting at the end to preserve the longest possible prefix. If still necessary, it can omit the oldest exchanges while keeping tool calls with their results. It retries up to four times. A failed or interrupted summary leaves the history intact. When a summary fails at the threshold, the turn goes on once with the full history, and a second failure ends it. A long turn may compact as often as it needs; it stops only after three compactions in a row that each filled up again within 8 messages. If the system prompt, tools and new message alone do not fit, it fails without paying for a summary.

The new context contains the summary, tool counts and the names of loaded skills, plus the user's messages (up to about 20,000 tokens; at least 1,000 tokens are carried even in short conversations), recent files (up to 20,000 bytes each, about 10% of the window in total) and quotes of visible replies and plain text tool results from the last six messages (up to about 3,000 tokens, without hidden reasoning or attachments). Those last three share one budget: at most half of the free space, and normally half of the history replaced, so files don't make a short conversation larger. A single long message keeps its start and end. Compacting in the middle of a turn also keeps the images of the current prompt (up to 4), tells the model about plan mode again and has it carry on. Read tracking survives compaction even for files left out of the prompt, and a subdirectory's `AGENTS.md` comes again with the next read there. An unanswered prompt stays intact after the checkpoint. Saved conversations keep the earlier transcript for replay. Only the latest checkpoint and subsequent messages go back to the model.

`PreCompact` and `PostCompact` [hooks](hooks.md) can observe or block a compaction. The desktop and terminal display context sizes, summary duration and reported token usage. The cache hit rate divides cache reads by total input including cached tokens. The trajectory separates summary generation from the first shorter request, which may need to rebuild the cache for the changed history. In `stream-json`, the `usage` events and final totals include summary requests. The `compact` event provides their breakdown. Do not add it to the totals again.

## Resuming conversations

Every CLI REPL and one-shot conversation is saved to `~/.harness/sessions/<id>.jsonl` (readable by its owner only) after each round of tool calls and at the end of each turn, so a crash loses at most the round under way; a conversation saved mid-turn resumes like any other. The file starts with a header line (the id, working directory, first prompt, model and times, plus title, system prompt, tools, effort, browser mode, project id, orchestrator and parent-session flags, interrupt/archive/worktree state) and then the history, one message per line. Sidecar files hold the trajectory (`.trajectory.jsonl`) and saved subagent transcripts. `/clear` starts a new file; the old one stays.

| | |
|---|---|
| `harness -c` / `--continue` | resume the latest conversation from this directory |
| `harness -r` / `--resume` | list this directory's conversations and pick one |
| `harness -r <id>` / `--resume=<id>` | resume that one; a unique prefix of the id is enough |
| `/resume`, `/resume <id>` | the same from inside the REPL |

They combine with one-shot mode: `harness -c "now run the tests"` or `harness -r <id> "..."` (a one-shot `--resume` needs the id). A resumed conversation continues under its id, on the model it last used if that is still configured, and in the REPL its last turns are shown again. Reasoning blocks are kept, so they are sent back to the model that produced them. Resuming resets read tracking.

Desktop conversations use a different store: the desktop app and its API save sessions, messages and runtime state in SQLite at `~/.harness/data.db` (`crates/server/src/storage.rs`). The CLI reads and writes only the JSONL files, so `harness --resume` cannot load a desktop conversation; the desktop app lists and resumes its own sessions. Both use the same tools and system prompt.

Ways to copy a conversation: in the CLI, `/fork [id]` (without an id it copies the current conversation, with one a saved conversation) creates a new session and prints its id, leaving the current conversation open; in the desktop app, every saved-session row and the conversation menu have **分叉会话 / Fork** (whole conversation), the final reply of each finished turn has **从此回复后分叉** (keep the conversation up to and including that reply), and `/fork` in the composer copies the whole conversation. These desktop actions open the new idle task right away. The main agent can also copy a conversation with the `fork_session` tool: without `session_id` it forks the current conversation, with only the completed turns before the running one; with a saved session's id or unique prefix it forks that conversation instead (in its working directory; the UI buttons fork into the current working directory). The fork gets its own id and a title ending in `(fork)`, keeps the source's messages and model, starts no turn and leaves the source untouched. File rewind checkpoints are not copied; a running task must be idle before the UI can fork it.

## Rewinding

As in Claude Code, every prompt you send in the REPL is a checkpoint: before `edit` or `write` (or an `office` / document tool) first changes a file after it, the file is kept as it was (or noted as not there yet). `/rewind`, or Esc twice at an empty prompt, lists the conversation's prompts (the most recent 20), the most recent first, with how many files each changed (up to 10 names). Pick one by its number, see which files going back to before it would change (`+3 -1`, `removed`, `recreated`), and choose what to restore:

| | |
|---|---|
| code and conversation | both of the below |
| conversation | that prompt and everything after it leave the conversation, and the prompt goes back into the input box to edit and send again; the files stay as they are |
| code | every file changed since is put back the way it was before that prompt, and files created since are removed; the conversation stays |

- Only changes made with `edit`, `write`, the `office` tool and the document tools (`doc_*`), a subagent's too, are tracked. What `bash` commands, MCP tools or your editor change is not, and restoring the code overwrites what you changed since in the files it puts back: it does not replace version control.
- Messages sent from the input box while a turn runs belong to that turn's prompt; a turn for a background subagent's report makes no checkpoint.
- A compaction removes the earlier checkpoints from rewinding: only prompts after it can be rewound to. The earlier checkpoints remain as review-only history.
- Rewinding resets read tracking. Bulk edits and overwrites require fresh reads.
- Checkpoints are saved with the session, the kept versions in `~/.harness/file-history/<id>/` (readable by their owner only), so they still work after `--continue` or `/resume`. A conversation rewound to its first prompt is no longer saved. In the desktop app, `回退…` under a task's `⋯` lists its prompts and goes back to before one, with the code, the conversation or both; the prompt goes back into the message box.

## Project notes

Harness loads global instructions from `~/.harness/` and project instructions from the nearest Git root down to the working directory. Outside Git only the working directory is checked for project instructions. Each directory contributes the first nonempty regular UTF-8 file in this order: `AGENTS.override.md`, `AGENTS.md`, then `CLAUDE.md`; the same name list applies under `~/.harness/`. A symlink, empty or non-UTF-8 file does not stop the search silently: an issue line is reported and the next name is tried. Set `"project_doc_fallback_filenames": ["CLAUDE.md", "TEAM.md"]` in settings to replace the fallback list or use an empty array to disable fallback. Restart to apply configuration changes.

Global instructions have a 20,000-byte limit. Project directories share 40,000 bytes. More specific scopes take precedence, subject to user instructions. Main agents, coordinators and subagents all receive the rules, wrapped in a `<harness-instructions>` section whose precedence header they can see (a literal `</harness-instructions>` in a file is escaped). Reading or editing files below the working directory attaches new or changed instructions on demand (20,000 bytes each), including after compaction. `--bare` disables automatic loading in the CLI.

Run `/init` to create or update `AGENTS.md` in the working directory; it starts a turn and accepts extra notes after it (`/init <notes>`). The model explores the repository, checks the implementation behind every claim about behaviour, corrects stale facts, preserves manual constraints and leaves accurate files unchanged. It may hand read-only exploration to `explore` subagents, which write nothing (`AGENTS.md` is always written by the model itself). That turn is offered `read`, `grep` and `glob` directly, even in code mode. Rules refresh after initialization, on resume and before each turn. A warning is reported when the loaded file was `AGENTS.override.md` or when no `AGENTS.md` was loaded.

In a git repository, the first message of a conversation (the REPL's first one, after `/clear`, each new desktop task; not a subagent's, and not a resumed conversation) also carries a snapshot of it, as Claude Code's does: the branch, the main branch (`origin/HEAD`), `git status --short` (up to 40 lines) and the last 5 commits, marked as taken when the conversation started. It goes in the message rather than the system prompt, whose cached prefix other conversations in the project share. Git runs for it without taking the index lock and without an fsmonitor program; the transcript and saved-session lists leave it out. `"git_status": false` in the settings turns it off.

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

A memory's `name` is at most 80 characters, its `description` at most 200, its body at most 32 KiB, and `type` is one of `user`, `feedback`, `project` or `reference` (the writing guidance; a file without frontmatter works too: its first line describes it).

A conversation starts with note names, descriptions and excerpts, about 4 KB each for global and repository notes; text that looks like a secret is left out of that list. The model reads one in full with `memory_read` when it matters — given an exact name it returns that memory, otherwise it searches names, descriptions and bodies by word (up to 30 hits). The list stays as it was until the next conversation, so saving something does not cost the prompt cache.

The model saves with `memory_save` only when you ask it to remember something or update a note. It is told to leave out what the code, git history or `AGENTS.md` shows, the state of the current task, and secrets; text in the form of a key or password is refused. `memory_save` never asks (deny and ask rules still apply, and plan mode refuses it), deleting (`memory_delete`) asks, and both show the previous text in the conversation. Subagents get no memory tools.

See memories with `/memory` (a read-only viewer; editing is done in the desktop panel under **记忆** or in the files). `/memory tidy` (**让 Harness 整理**) has the model look for outdated, repeated and needless ones and propose changes before making any. `"memory": false`, `/memory off` or the switch in the settings turns memory off for new conversations; in the desktop projects it also turns off the conversation history search, where the main agent gets `session_search` and `history_read` over past conversations' visible text (SQLite full-text search that also handles short Chinese phrases). `--bare` leaves memory out of CLI runs too.

The desktop imports the notes of earlier versions once, when it opens their workspace. The originals stay in `~/.harness/data.db`. The automatic memory-learning feature of earlier versions has been retired; explicit notes are the only memory.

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

Skills are discovered in `.harness/skills/`, `.claude/skills/`, `.agents/skills/` (the location Codex and other agents share), `~/.harness/skills/`, `~/.claude/skills/` and `~/.agents/skills/` (earlier wins on name clashes), and come with [plugins](plugins.md). Only each skill's name and description (cut to 300 characters) go to the model up front, listed in the `skill` tool; the body is loaded when the model calls that tool or when you type `/<name>`. Bundled scripts and reference files are used through the normal tools, relative to the skill's base directory, which the loaded skill states.

The model can also install a skill itself with `install_skill`: one skill from a public GitHub repository (`owner`, `repo`, `path`, `ref`) into `~/.harness/skills`, validated and refusing to overwrite an existing one. It is refused when the sandbox has no network.

As in Claude Code:

- `$ARGUMENTS` in the body is replaced by the arguments, `$ARGUMENTS[N]` or `$N` by the Nth (from 0, split like a shell would), and `$name` by the one at the position of `name` in the frontmatter's `arguments` list; `\$` keeps a `$`. Arguments no placeholder took are appended as `ARGUMENTS: …`. `${CLAUDE_SKILL_DIR}` and `${CLAUDE_PROJECT_DIR}` are replaced by the skill's and the working directory.
- Skill shell commands use permission checks for both user and model invocations. Shell arguments are quoted. Both `PermissionRequest` and `PreSkillShellCommand` can intervene. A command blocked by a hook reports it instead of failing the skill.
- YAML supports `when_to_use`, `paths`, `shell` (`bash` or `powershell`), `hooks`, `effort`, `allowed-tools` and `disallowed-tools`, plus `arguments`, `model` and `disable-model-invocation`. Grants last for the turn. Direct invocations can switch `model` for that turn. Templates support `${CLAUDE_SESSION_ID}`, `${CLAUDE_EFFORT}` and file mentions. Nested skills and `agents/openai.yaml` with `policy.allow_implicit_invocation: false` are recognized.
- `disable-model-invocation: true` keeps the model from loading a skill (only `/<name>` runs it); `user-invocable: false` keeps it out of the `/` commands. The legacy `hide-from-slash-command-tool` is honored too.
- `context: fork` runs the skill in a [subagent](#subagents-and-worktrees) of its own: loading it starts one with the skill's text as its prompt, and only its report comes back (for `/<name>`, the report goes to the model, which takes it from there). `agent` picks the subagent type (default `general-purpose`), `model` its model (`<provider>/<model>`; `inherit` or an empty value means the default, any other name is used as written), and `allowed-tools` (`Read, Grep, Bash(git status:*)`; what is in parentheses is ignored) leaves it only those of its agent's tools. A subagent, which starts no subagents, loads such a skill in place instead.

Claude Code's commands, the older form of a skill, work too: each Markdown file in `.harness/commands/`, `.claude/commands/` or the same under `~` (earlier wins) runs as `/<file name>`, and a subdirectory adds a part (`frontend/component.md` is `/frontend:component`). They take the same frontmatter (`description`, else their first line describes them) and placeholders, and the model can load them through the `skill` tool unless `disable-model-invocation` is set. A skill wins over a command of the same name.

## Subagents and worktrees

Use `harness --agent NAME` or choose an agent in the desktop app. Definitions can set `maxTurns`, `background`, `color`, `skills` (preloaded as instructions), and `memory` (`user`, `project` or `local` under `.harness`). A custom main agent can prepend `initialPrompt`; plugin agents ignore it. Claude model names inherit the configured model unless qualified with a provider. A cancelled stream keeps the visible partial reply.

The main agent can hand a task to a subagent with the `agent` tool. A subagent works in a conversation of its own, with its own system prompt and tool set, and only its final report comes back, which keeps long searches out of the main context. Several subagents started in one response run in parallel. `agent`, `message_agent`, `stop_agent` and `wait_tasks` are called directly only, not from [`code`](tools.md#code-mode) scripts, so a script's timeout or failure cannot lose a report.

- **`explore`** (built-in): finds things out in local files without changing them. Its tools are `grep`, `glob`, `read` and read-only `code`; it uses `effort: medium`.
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

- **Custom agents default to read-only**: a read-only agent only gets tools marked read-only (`read`, `grep`, `glob`, `lsp`, `skill` when it has no shell commands or forks, `code` when everything it can call is read-only, and MCP tools whose server sets `readOnlyHint`), even if its `tools` list names others. `tools` narrows further. An agent without `bash` does not get `bash_output`, `kill_shell` or `wait_tasks` either, having no background commands. The `agent` tool lists each type as read-only or able to modify files by the tools it actually gets, with its description cut to 400 characters.
- Subagents cannot start subagents. Their file reads use their own tracker, so they never count as reads for the main agent's `edit` and `write`.
- Model: the `agent` call's `model`, else the agent's `model`, else `subagent_model` / `HARNESS_SUBAGENT_MODEL`, else the model the conversation is on now (after any `/model` or `/effort`); any `<provider>/<model>` or bare model name. A `fork` inherits the conversation's model and rejects `model`. Effort: the `agent` call's `effort`, else the agent's, else the conversation's. `inherit` or an empty value counts as unset; any other name is used as written.
- Tools may be named as in Claude Code (`Read`, `Bash`, `KillShell`); they map to the harness's own (`LS` to `glob`). A `name` the harness cannot use (one with a space, as Claude Code allows) gives way to the file's name.
- `/agents` lists the available types.

### Background subagents and follow-ups

- **Foreground** (the default): the `agent` call waits for the report. A message you send meanwhile ends the wait, not the subagent: the main agent reads your message, and the report arrives later. Interrupting the turn stops the subagents it waits for; the main agent hears of it with your next message and can continue them.
- **Background** (`run_in_background: true`): the call returns at once with the subagent's `agent_id`, and the main agent carries on. When the subagent is done, its report goes to the main agent with its next request: during a turn, after the tool calls running then (or, if the model was writing its answer, it carries on instead of ending the turn); after the turn, in a turn of its own. The REPL starts that turn while the prompt is empty. Anything you have typed is kept, and the report goes along with your message instead. One-shot mode waits for background subagents before it exits, showing what each did last, and a desktop task starts the turn when it is idle. Background subagents keep running when you interrupt the turn.
- **Reports**: every report reaches the main agent once, as the result of the call that waits for it or in a later message. A report it did not get before the app quit comes with your next message after the conversation is resumed.
- **Follow-ups**: every subagent keeps its conversation, which is saved with the main one. `message_agent` continues one that finished, failed or was stopped, with its context, model, tools and worktree, also after a restart. One that is working reads the message at its next step; `delivery` is `steer` (default) or `queue`. Either way the call waits for the report that follows, or with `run_in_background` returns at once. `stop_agent` stops one; changes it made remain. An `agent_id` is the type and a number, such as `explore-2`.
- `/tasks` lists this conversation's subagents (as well as background commands and MCP tasks); `/stop <id>` stops one and `/stop` every running one. The main agent hears about subagents you stopped with your next message. In the desktop app each subagent's card has a Stop button.
- Agents running at once (the main agent, its subagents, desktop tasks) change files one at a time: `edit` and `write` refuse a file another changed since this one read it, rather than write over that change (told by its modification time, size and a hash of its contents, since Linux often gives two writes a millisecond apart one time). A file must have been read in full before `write` replaces it: a partial `read` (with `offset` or `limit`, or past the read limits) allows only `edit` of what was shown. `edit` and `write` write through a temporary file in the same directory and a rename, so a reader never sees a file half written; an existing file keeps its permissions, and a symlink stays a symlink.
- At most 8 subagents of a conversation run at once. `/clear`, `/resume`, deleting a desktop task or quitting stops those running. They are saved with their conversation (in the CLI under `~/.harness/sessions/<id>.subagents/`), at least every 30 seconds while they work, and are there again when it is resumed. One whose conversation an earlier version did not save can be viewed but not continued.

### Worktree isolation

A subagent or desktop task that works in a worktree of its own is kept apart from the main checkout. An `agent` call with `isolation: "worktree"`, an agent definition whose frontmatter says `isolation: worktree` (unless the call overrides it), or the `worktree.auto_isolation` policy ([settings](settings.md#worktrees)) asks for one: with `conflict`, any workspace-writing subagent or task gets an automatic worktree when another writer is already working in the main checkout; with `always`, every one does.

- The worktree is a new branch `harness/<name>` from the commit checked out now (`worktree.base_ref: "default"` uses `origin/HEAD`, falling back to `HEAD`), checked out under `~/.harness/worktrees` by default (`worktree.root` moves it), in the same subdirectory of the repository. It sees committed files only, not uncommitted changes. It gets the gitignored files matching `worktree.copy` or the repository's `.worktreeinclude`, the main checkout's `worktree.symlink_directories`, then runs the `worktree.setup` commands in its root.
- It is confined: `edit` and `write` refuse paths in the main checkout or another worktree, `bash` cannot `cd` into them or point `git` at them (the sandbox, when on, also allows writes only to this worktree and the shared git metadata it needs to commit, and keeps the main index/HEAD, config and hooks read-only); a program that itself opens absolute paths is only stopped when the sandbox is on; MCP tools and hooks run outside the sandbox too, so they can still write absolute paths.
- Automatic isolation is bounded by `worktree.auto_limit` (default 8 automatic worktrees at once) and `worktree.timeout_ms`; when it is not possible (not a repository, no `HEAD`, a dirty tree, creation failed) work falls back to the main checkout with a notice.
- When a run ends, a worktree it changed nothing in is removed unless the subagent still has background commands running there; a branch with commits of its own is never deleted. A process killed outright leaves its worktrees; the next one that makes a worktree — and the next CLI or server start — removes those holding nothing, with their branches, and drops the registration and no-commit branch of one whose directory was removed (ownership files live in `~/.harness/worktree-owners`, hidden from the sandbox; git runs in a worktree only while its `.git` still points into the repository, with fsmonitor off, and hooks off when sweeping). Otherwise its report says where the changes are (files, commits, the branch it actually checked out, untracked files) and how to review, merge and remove them, which is up to you.
- `harness --worktree[=NAME]` starts a CLI conversation in a worktree itself.

### Session orchestration

With subagents enabled in the desktop app, the main agent of a task also gets six `session_*` tools for the other conversations (tasks) in the same workspace: `session_create`, `session_list`, `session_send`, `session_wait`, `session_read` and `session_stop`. One conversation can fan work out to others, message a running or idle one (steering its next step or starting a new turn), wait for a turn to end, read its latest reply or last messages, and stop a running turn while keeping the saved conversation. Subagents do not get them, and the CLI does not register them.

- **Projects**: every session can belong to a project (`project_id`, set when creating a task with `POST /api/tasks` or changed with `POST /api/sessions/{id}/project`). `session_create` takes only `prompt`, `title`, `model` and `effort`; it always inherits the calling session's project. `session_list` is limited to the caller's own project and can filter by running state. Most task results carry the `project_id` (`task_ref` users such as `session_list` and `session_wait`).
- **Non-blocking**: `session_create` returns the new `session_id` and `task_id` at once; the new session runs in parallel. When its turn finishes, a `<session-notification>` report with its status and latest reply is pushed into the creating session's inbox, which starts a turn for it when it is idle (like a background subagent's report). `session_wait` never blocks: it returns a status snapshot immediately. When the creating session retrieves a finished child's snapshot (`active: false`), it acknowledges that child's pending completion report so the report does not wake it again; a query by another session never consumes the creator's report. Repeated completion reports for the same session replace the pending one instead of queueing duplicates.
- **Projects vs workspaces**: a *workspace* is a folder the desktop is open in (the sidebar's `工作区` list); a *project* is a group of conversations identified by `project_id` (the sidebar's `项目` list and overview). They are different things: one workspace can hold several projects.
- **Coordinator entry**: a project is started from its own `新建项目` entry, not from a regular chat. It creates a coordinator task (`orchestrator: true` in `POST /api/tasks`, needs subagents enabled), with a generated project id when none is given. Its tool list is `session_*`, `session_search` / `history_read`, the memory tools, `ask_user_question`, `advisor`, `read`, `glob`, `grep` and `tool_search` — it never edits or runs commands itself: its prompt tells it to dispatch every piece of work with `session_create`, one session per independent task, and the sessions it dispatches inherit that project. Regular chats keep `session_*` too, for handing an independent thread to a session, and the prompt tells the model when to use a subagent (inside this conversation, ephemeral report) instead of a session (a separate visible conversation).
- **Overview**: `GET /api/sessions/overview` is the project-level view for the desktop sidebar: sessions grouped by `project_id`, each with its `status`, whether it is `waiting_on_user` (a pending permission or question), its `last_text` and `orchestrator` flag, and per-group `running` and `waiting_on_user` counts.
