# Permissions and sandbox

## Permissions

By default the CLI runs every tool call without asking; the OS [sandbox](#sandbox) is what contains the model's commands. The desktop app is stricter: unless `desktop.full_access` is true, it sets the default mode to `default` and asks for every `Bash` and `ssh` call ([desktop settings](settings.md#desktop-settings)). The `permissions` section of the [settings](settings.md), in Claude Code's format, can make it ask first, or refuse:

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

- Rules take Claude Code's permission syntax, as hooks' `if` does: a tool by its name or Claude Code's (`Bash`, `Edit`, `read`), with what its command starts with (`git commit:*`) or what its path matches (`src/**`, as written or relative to the working directory, or to a worktree subagent's worktree, with `.` and `dir/..` taken out, so `Read(.env)` covers `./.env`) in parentheses. `mcp__<server>` is all of that server's tools, and a trailing `*` any tool whose name starts so. Network tools also take domain rules: `WebFetch(domain:docs.rs)`, `chrome_navigate(domain:*.github.com)`; allowing one for the session suggests the page's domain.
- A compound command (split at `&&`, `||`, `;`, `|`, `|&`, `&` and newlines, outside quotes; redirections such as `2>&1` do not split it) is denied or asked about when any of its commands is, and allowed without asking only when every one of them is allowed, by one rule or another: `Bash(cargo test:*)` allows `cargo test 2>&1` but not `cargo test && make`. A `Bash(…)` pattern never allows a command with a command substitution (`$(…)`, backticks, `<(…)`), a heredoc, a `#` comment or `$'…'` quoting; `Bash` alone allows every command.
- As in Claude Code, rules match each command with and without its wrappers: `timeout`, `time`, `nice`, `nohup`, `stdbuf`, `command`, `builtin`, `noglob` and `xargs` without options, so `Bash(npm test:*)` allows `timeout 30 npm test` and `nice -n 5 npm test`. An allow rule also looks past leading assignments of variables that only change output or logging (`CI`, `CLICOLOR`, `COLUMNS`, `FORCE_COLOR`, `LANG`, `LC_ALL`, `NO_COLOR`, `NODE_ENV`, `PYTHONUNBUFFERED`, `TERM`, `TZ`, …; only values without `` ` `` or `$`), not of others (`PATH=. npm test` asks); a deny or ask rule looks past any assignment, so `Bash(rm:*)` denies `FOO=1 nohup rm -rf x`. Runners such as `npx`, `watch` or `docker exec` are not stripped.
- Commands that only read run without a rule, in every mode but where a deny or ask rule says otherwise, as Claude Code's built-in set does: `ls`, `cat`, `head`, `tail`, `grep`, `wc`, `diff`, `stat`, `du`, `echo`, `pwd`, `cut`, `tr`, `basename`, `dirname`, `realpath`, `which` (`-a`, `-s`), `find` without `-exec`, `-delete`, `-fprint` and the like, `cd` into a directory under the working one, and reading forms of `git` (`status`, `diff`, `log`, `show`, `blame`, `ls-files`, `rev-parse`, …; not `grep`, whose `-O` runs a program; `branch`, `tag`, `remote` and `stash` only listing; no options before the subcommand but `--no-pager`, no `--output` or `--ext-diff`). The list is the harness's own: Claude Code does not publish its whole set. Such a command still asks when it redirects to or from a file (only `/dev/null` and `2>&1`-style redirections are fine), expands something (`$VAR`, `~`), is named by a path or with quotes (`/bin/ls`), names a file a `Read` deny rule covers (any relative path after a `cd`, when there is such a rule), or has an unquoted glob while there is such a rule (`find` and `git` never take one); `git` asks after a `cd` elsewhere in the same command, where it could run another repository's hooks. So `cargo test && git status` needs only `Bash(cargo test:*)`.
- A rule allows the command, not the files it redirects to or from (`> file`, `>> file`, `2> file`, `&> file`, `< file`) or writes with `tee`, as in Claude Code: a rule lets such a command run without asking only when each file is in the working directory or an `Edit` (`Read`, for `<`) allow rule covers it, and is named plainly (no `$VAR`, `~` or glob). `Bash(cargo test:*)` runs `cargo test > out.log` but asks for `cargo test > /tmp/out`; `/dev/null` and `2>&1` are always fine. An `Edit` deny rule refuses a command writing a file it covers that way, and a `Read` deny rule one reading it, in every mode: with `Edit(.env)` denied, `echo x > .env` is refused.
- What decides a call, in order:
  1. A deny rule refuses it in every mode, a PreToolUse hook's `allow` included.
  2. In plan mode, a call that changes things is refused here, before any allow rule, hook allowance or MCP approval can permit it. Network tools are the exception: they fall through and ask.
  3. An ask rule asks, in every mode.
  4. MCP servers' approval modes can ask (`prompt`, `writes`) or approve (`approve`); a PreToolUse or `PermissionRequest` hook can ask or allow, unless a deny rule refuses it or an ask rule asked.
  5. An allow rule, or one you allowed for the session (which lasts only for that session), lets it run.
  6. Otherwise the mode decides:

| Mode | |
|---|---|
| `bypassPermissions` (CLI default) | everything runs |
| `default` | what only reads runs; the rest asks. Read-only tools include `read`, `grep`, `glob`, `lsp`, MCP tools marked read-only, read-only `chrome_*` tools, `ask_user_question`, `tool_search`, `wait_tasks`, `bash_output`, `kill_shell`, memory reads, the Office document readers, a read-only `skill`, and `code` / `agent` when everything they can call is read-only. Network tools (`web_fetch`, `deepseek_*`, `chrome_navigate`, `advisor`, `install_skill`) always ask here, and the commands above that only read run unasked. In the sandbox `bash` runs too unless `"auto_allow_bash": false` in the `sandbox` section |
| `acceptEdits` | as `default`, and `edit` and `write` run for files in the working directory |
| `plan` | only what reads runs (commands that only read too); network tools ask, and a rule can allow them; everything else that changes things is refused, and the model is told to research and present a plan. Leaving plan mode tells it it may go ahead |

- The tools that start or wait for other work never ask: `agent`, `message_agent`, `stop_agent`, `wait_tasks`, `bash_output`, `kill_shell`, `code`, `memory_save`, and the six `session_*` tools (`session_create`, `session_list`, `session_send`, `session_wait`, `session_read`, `session_stop`). Deny and ask rules still apply to them first. The calls of subagents do ask, as subagents share their conversation's permissions and mode; a background subagent's question shows like the main agent's. The `ssh` tool is an ordinary checked tool and asks in `default`.
- In the REPL a question takes the input box's place: `Allow bash(make)?` with what it needs asking for (an edit's lines too; a command or `code` script whole when the title shows only part of it, and another tool's input (an MCP tool's, say) field by field unless the title holds all of it, up to 12 rows, the rest in the Ctrl+O transcript, which opens while it asks), and 1 to allow it, 2 to allow it and calls like it for the session (`Bash(make:*)`, `Edit`; a rule for each command of a compound one not allowed yet, up to five, and no such choice when rules could not cover the whole command), or the last choice or Esc to refuse it, telling the model to do something else. In the desktop app it shows in the task with buttons, and the whole command or input. A `PermissionRequest` [hook](hooks.md) runs first and may decide instead. Where no one can be asked (one-shot mode, redirected input, a forked skill), the call is refused, and the model is told how it could be allowed.
- Shift+Tab, `/permissions [mode|rules]` or `--permission-mode MODE` change the mode; the cycle is `default` → `acceptEdits` → `plan` → `bypassPermissions`. The mode line under the input box is shown unless both the current mode and the configured default are `bypassPermissions`. In the desktop app a task's mode is changed with `/permissions <mode>` in that task's input ([desktop API](desktop-api.md)); there is no menu for it.
- Skills can narrow calls for a turn through frontmatter `allowed-tools` / `disallowed-tools`; a skill's `` !`command` `` lines and `@file` mentions are re-checked while they run, and skills can also add hooks (see [settings](settings.md)).

## Sandbox

`harness --sandbox` (or `HARNESS_SANDBOX=1`, or `"enabled": true` in the settings' `sandbox` section) runs the model's `bash` commands and `grep` / `glob` searches in an OS sandbox: Seatbelt (`sandbox-exec`, built in) on macOS, [bubblewrap](https://github.com/containers/bubblewrap) on Linux (`apt install bubblewrap` / `dnf install bubblewrap`; it needs unprivileged user namespaces, which some containers lack). `--no-sandbox` or `HARNESS_SANDBOX=0` turns it off for one run. If the sandbox cannot start, the harness exits rather than run without it.

- **Reads**: everything except `deny_read`, plus the harness's private directories: `~/.harness/chrome/run` (the sockets through which the [Chrome](tools.md#chrome) tools reach your browser), `~/.harness/worktree-owners`, `~/.harness/oauth`, `~/.harness/runtime-processes`, `~/.harness/data.runtime-locks` and `~/.harness/plugins/secrets.json`.
- **Writes**: only the working directory, the temp directories (`/tmp`, `/var/tmp`, `$TMPDIR`, and on macOS the per-user temp and cache directories), `allow_write`, and the worktrees root (default `~/.harness/worktrees`) where the main agent manages worktrees. A subagent in one worktree gets narrower rules: it may write its own worktree and the shared git metadata it needs to commit (not the main index/HEAD, config or hooks) but not the main checkout or another worktree. In the working directory, `.harness/`, `.claude/`, `.mcp.json` and, in a git repository, `.git/hooks/`, `.git/config`, `.git/config.worktree` and `.git/commondir` (which names the repository whose config git reads) stay read-only, because they make code run outside the sandbox later (MCP servers, hooks, `core.fsmonitor`); so do `commondir` and `config.worktree` in each linked worktree's `.git/worktrees/<id>/`. `.git` and those worktree directories cannot be renamed or removed (so `git worktree remove` runs outside the sandbox). Note that `.git/index` and `.git/HEAD` are not protected from writes by the main sandbox. On Linux, where bwrap mounts a stand-in over a protected path that does not exist yet, the stand-in for a missing `.git/commondir` is a file holding `.` (git then reads `.git` as before; an empty one would stop it), made by the harness while sandboxed commands run and removed after: meanwhile `git rev-parse --git-common-dir` prints an absolute path, and a harness that is killed leaves the file until its next sandboxed command.
- **Network**: loopback only (local servers and tests work; DNS and outbound connections fail), unless `"network": true`. With the sandbox on and `network` off, the harness's own network tools also refuse to run: `web_fetch`, `deepseek_search`/`deepseek_fetch`, all `chrome_*` tools, `install_skill`, advisor consultations, and legacy/OpenDocument conversion through LibreOffice.
- Commands run in a new session without a terminal. On Linux they also get their own PID namespace, so background jobs end with the command; on macOS, setuid programs (`sudo`, `ps`) cannot run.

The `read`, `edit`, `write` and `lsp` tools check the same rules, as do the `office` authoring tool's writes, `install_skill`'s destination and `@file` mentions. `/sandbox` shows the rules, the REPL banner says `sandboxed`, and the system prompt tells the model the limits, so it reports a blocked action instead of working around it. MCP and language servers, [hooks](hooks.md), skills' hooks and the harness itself are not sandboxed.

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
