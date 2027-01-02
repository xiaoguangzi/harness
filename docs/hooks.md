# Hooks

Hooks run your own commands at points of the agent loop: to block dangerous commands, format files after an edit, add context to a prompt, or keep the model working until the tests pass. They follow [Claude Code's hook format](https://code.claude.com/docs/en/hooks), which Codex shares, so scripts written for those work here. Declare them under `hooks` in the [settings](settings.md):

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
| `PreCompact` | before the conversation is [compacted](agent.md#compaction) | `manual` (`/compact`), `auto` | keep it from being compacted (exit 2 or `decision: "block"`); an automatic compaction is then skipped and the request goes as it is, which may overflow the context |
| `PostCompact` | after it was compacted | `manual`, `auto` | nothing; it gets the summary |
| `SessionStart` | before the first request of a conversation, and after `/clear`, `/resume` or a compaction | `startup`, `clear`, `resume`, `compact` | add context |
| `SessionEnd` | when a conversation that sent a request ends: before `/clear` or `/resume` replaces it, when you quit the REPL, at the end of a one-shot run, when its desktop task is deleted | `clear`, `resume`, `prompt_input_exit`, `other` | nothing; it gets 1.5 s unless it sets `timeout` (at most 60 s) |
| `Notification` | when the REPL's prompt, or a desktop task, has waited 60 s for you after a turn | `idle_prompt` | nothing; it gets `notification_type`, `message` and a `title`, e.g. to show a desktop notification |
| `PermissionRequest` | before you are asked about a tool call ([permissions](permissions.md)) | tool name | decide instead of you: `hookSpecificOutput.decision.behavior` `"allow"` or `"deny"` (with a `message` for the model); it gets `permission_suggestions` too |

Additional events: `UserPromptExpansion`, `PreSkillShellCommand`, `PostToolBatch`, `PermissionDenied`, `StopFailure`, `Interrupt`, `PreModelRequest` and `PostModelRequest`. Request diagnostics run per attempt. `Skill` input includes `skill` and `args`. The settings schema also accepts `InstructionsLoaded`, but nothing fires it.

- A hook runs as `sh -c <command>` in the working directory (a worktree subagent's worktree, which its input's `cwd` names too), outside the sandbox, with `$CLAUDE_PROJECT_DIR` and `$HARNESS_PROJECT_DIR` set to the directory the harness started in. With `args` (a list of strings), `command` is started directly with them instead, without a shell, so nothing in them is expanded or split (a plugin's `${CLAUDE_PLUGIN_ROOT}` and the like are still replaced). It gets the event as JSON on stdin: `session_id`, `transcript_path` (the saved session file), `cwd`, `hook_event_name`, `model`, `permission_mode` (the conversation's [permission mode](permissions.md), `bypassPermissions` when none is attached), `turn_id`, `conversation_id`, `workspace_roots`, `agent_id` and `agent_type` in a subagent (a subagent's `Stop` also carries a null `agent_transcript_path`), and the event's own fields (`tool_name`, `tool_use_id`, `tool_input`, `tool_response` or `error`; `prompt`; `stop_hook_active`, `last_assistant_message`; `trigger`, `custom_instructions`, `compact_summary`; `source`, `reason`).
- Exit code 0: stdout is read as JSON if it starts with `{` (`continue` / `stopReason`, `systemMessage`, `decision` / `reason`, `hookSpecificOutput`), otherwise it is context for the model for `SessionStart`, `SubagentStart` and `UserPromptSubmit`, and ignored for the rest. Exit code 2 blocks, with stderr as the reason. Another exit code, a timeout, a command that cannot start or bad JSON is shown to you and changes nothing, unless the hook sets `"onFailure": "block"` (accepted for `command`, `http` and `mcp_tool`): then a failure blocks as exit code 2 would, for a guard that must not be skipped when it breaks. `continue: false` ends the turn.
- Default timeouts depend on the action: `command` and `mcp_tool` 600 s, `prompt` and `http` 30 s, `agent` 60 s. `timeout` overrides them.
- Tools also match, and appear to hooks, under their Claude Code names: `bash` is `Bash`, `read` / `edit` / `write` / `grep` / `glob` / `lsp` are `Read` / `Edit` / `Write` / `Grep` / `Glob` / `LSP`, `web_fetch` is `WebFetch`, `deepseek_search` is `WebSearch`, `agent` is `Agent` (or `Task`), `ask_user_question` is `AskUserQuestion`, `bash_output` is `BashOutput`, `kill_shell` is `KillShell`, `message_agent` is `SendMessage`, `skill` is `Skill`, `stop_agent` is `TaskStop`, `tool_search` is `ToolSearch`, `glob` also matches `LS`; MCP tools keep `mcp__<server>__<tool>`. A matcher made of names (`Edit|Write`, `Edit,Write`) matches them exactly, anything else is a regular expression (`mcp__fs__.*`), and an empty one or `*` matches everything. Input field aliases are understood too: the file tools' `path` also comes as `file_path` (and `filePath` for `lsp`), `skill`'s `name` as `name`, `args` as `arguments`, `agent`'s `agent_type` as `subagent_type`, `bash`'s `timeout_ms` as `timeout`, `bash_output`'s `shell_id` as `bash_id`, `grep`'s `case_insensitive` / `context` as `-i` / `-C`, `message_agent`'s `agent_id` as `to`, `stop_agent`'s `agent_id` as `task_id`. An `updatedInput` may use either name.
- `permissionDecision: "ask"` makes the call ask the user ([permissions](permissions.md)), and `"allow"` lets it run without asking, unless a deny rule refuses it or an ask rule asks; in plan mode it does nothing for a call that changes things.
- A `prompt` hook (`{"type": "prompt", "prompt": "…", "model": "…", "timeout": 30}`) asks a model instead of running a command: the conversation's, or `model` when it names one the providers know. The event's input JSON goes in place of `$ARGUMENTS` in the prompt (after it, without one), and the model answers `{"ok": true}` or `{"ok": false, "reason": "…"}`; `ok: false` acts like exit code 2 with the reason, so a Stop prompt hook sends the model back to work. The `agent` kind is the same idea with read, grep and glob tools, up to 50 turns, and a 60 s default timeout.
- All the hooks matching an event run at once, at most 12 at a time; a command listed twice runs once. Hooks run in subagents too (`SubagentStop` instead of `Stop`) and in desktop tasks (`InstructionsLoaded` aside; plugin hooks are not loaded in the desktop app).
- What hooks tell the model arrives in `<hook-feedback>` blocks; what they have for you (a `systemMessage`, a refusal, a failure) shows as a `⚑` line.
- `if` narrows a hook of a tool event to some calls, in Claude Code's permission syntax: `Bash(git commit:*)` or `Bash(git push *)` (the command, or a part of a compound one, starts so, with or without the wrappers and assignments permission rules look past; `*` matches anything), `Edit(src/**/*.ts)` (the file path), or a tool's name alone. Paths are matched as written relative to the working directory and the worktree directory; a hook `if` on an event without `tool_input` is ignored. A hook with `async: true` runs in the background without holding up the call; what it has for the model goes with the next request. With `asyncRewake: true` it does too, and if it exits with code 2 the model is woken with its `rewakeMessage` (or `rewakeSummary` when only that is given) and the hook's reason, in a turn of its own if it is idle.
- `SessionStart` runs before the first `UserPromptSubmit`.
- Hooks also accept `http` (HTTPS or loopback HTTP; no redirects, no URL credentials, replies over 1 MiB are refused), `mcp_tool` (templates `${field}` are bound from the event, and the call goes through the conversation's permission rules, asking if needed) and `agent` (a reviewer limited to read, grep and glob). Only explicitly listed `allowedEnvVars` expand in HTTP headers. Command hooks support `shell` (`bash`, `sh` or `powershell`, the latter run as `pwsh -NoProfile -NonInteractive -Command`), `once` (per event and action for the session), `statusMessage` and `rewakeSummary`. Session start commands can append literal `export KEY=value` lines to `$CLAUDE_ENV_FILE` (optional `export`, quotes and `#` comments are accepted, up to 1 MiB); the exported environment goes to the model's `bash` commands, not to hook commands, which only get plugin variables and `CLAUDE_ENV_FILE` themselves. Cursor plugins can use flat `hooks-cursor.json` entries, whose event names are remapped (`sessionStart`, `beforeSubmitPrompt`, `beforeShellExecution`, `afterShellExecution`, `beforeReadFile`, `afterFileEdit`, `beforeMCPExecution`, `afterMCPExecution`, …).
