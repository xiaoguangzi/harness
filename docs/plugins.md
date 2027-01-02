# Plugins and language servers

Plugins are in [Claude Code's format](https://code.claude.com/docs/en/plugins-reference): a directory bundling skills, commands, subagents, hooks, MCP and language servers, usually installed from a marketplace (a repository listing plugins in `.claude-plugin/marketplace.json`). [Codex's plugins](https://developers.openai.com/codex/plugins/build) load as well (see below). `harness plugin` installs and manages them (`/plugins …` in the REPL does the same):

```sh
harness plugin marketplace add your-org/plugins   # owner/repo, a git URL (#ref for a branch or tag), a directory or a marketplace.json
harness plugin install fmt@team                   # fetch it, enable it, and ask for the settings it needs
harness plugin list --available                   # the installed ones, and what the known marketplaces offer
harness plugin disable fmt@team                   # also: enable, uninstall [--keep-data], configure, update, validate PATH [--strict]
harness plugin marketplace remove team            # also: marketplace list; add --auto-update
harness --check-plugins                           # load them all, say what loaded and what not, and exit
```

They edit the [settings](settings.md), keeping the rest of the file as it is; plugins are enabled there under Claude Code's keys, by `<plugin>@<marketplace>`, which you may also write yourself:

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

- `claude-plugins-official` ([anthropics/claude-plugins-official](https://github.com/anthropics/claude-plugins-official)) and Codex's `openai-curated` ([openai/plugins](https://github.com/openai/plugins)) are known without declaring them, and so is Codex's personal marketplace, `~/.agents/plugins/marketplace.json`, by the name it gives itself. Other marketplaces come from `github` (`repo`, `ref`, `path`), `git` (`url`, `ref`, `path`), `directory` (`path`, read in place, so edits apply at the next start) or `file` (`path` to a `marketplace.json`). A marketplace's `metadata.pluginRoot` is used for bare relative plugin sources.
- Marketplaces also support `url`, `settings`, `npm` and Git `sparsePaths`. Plugin sources include local paths, Git, npm, archives and explicitly approved installer commands. Git and npm operations have timeouts.
- Startup uses cached versions under `~/.harness/plugins`. Use `harness plugin install NAME@MARKET`, `harness plugin update` or `/reload-plugins` to fetch missing content. Updates retain versions still in use by running sessions.
- A marketplace with `"autoUpdate": true` (`marketplace add --auto-update`) is fetched again in the background at every start, with its plugins; the new versions apply from the next start, and what happened goes to `~/.harness/plugins/auto-update.log`. Without it, versions move only when you update.
- A plugin's data directory (`${CLAUDE_PLUGIN_DATA}`) is `~/.harness/plugins/data/<id>`, where `<id>` is the plugin id sanitized to `[A-Za-z0-9_-]` (`fmt@team` becomes `fmt-team`); `uninstall` deletes it unless given `--keep-data`.
- `--plugin-dir PATH` accepts a plugin, a directory of plugins or a ZIP. `--plugin-url URL` loads Git or HTTPS ZIP sources. Use `harness plugin validate PATH [--strict]` to check a plugin without starting servers.

Each part of a plugin is named after it, as in Claude Code:

| Part | Where | As |
|---|---|---|
| Skills | `skills/<name>/SKILL.md`, plus the manifest's `skills` directories | `/<plugin>:<name>` and the `skill` tool |
| Commands | `commands/**/*.md`, or what the manifest's `commands` names (files, directories, or a map to a `source` file or `content`) | `/<plugin>:<name>` (a subdirectory adds a part: `/<plugin>:db:migrate`); the model can load them as skills unless `disable-model-invocation` |
| Agents | `agents/**/*.md`, or the manifest's `agents` | `<plugin>:<dir>:<name>` (or `<plugin>:<name>`), a [subagent](agent.md#subagents-and-worktrees) |
| Hooks | `hooks/hooks.json` plus the manifest's `hooks` | run with yours ([hooks](hooks.md)) |
| MCP servers | `.mcp.json` plus the manifest's `mcpServers` | `plugin:<plugin>:<server>`, tools `mcp__plugin_<plugin>_<server>__<tool>` |
| Language servers | `.lsp.json` plus the manifest's `lspServers` | the `lsp` tool ([language servers](#language-servers)) |
| Executables | `bin/` | on the `PATH` of the model's commands, after yours; the system prompt names them |

- `.claude-plugin/plugin.json` is optional; without it a marketplace entry stands in for it, and the plugin's name is the directory's. Manifest paths must stay inside the plugin.
- Codex's and Cursor's layouts are found too: catalogs in `.agents/plugins/marketplace.json` or `.cursor-plugin/marketplace.json` (their paths start from the directory holding `.agents/`), `local` sources and `url` sources with a `path`, manifests in `.codex-plugin/plugin.json` or `.cursor-plugin/plugin.json`, and an [Agent Plugins](https://agent-plugins.org) `plugin.json` at the root (skills in `skills/`, MCP servers in `mcp.json`, hooks under `extensions."com.openai"`). Hooks and MCP servers also get Codex's `PLUGIN_ROOT` / `PLUGIN_DATA`. Codex's apps (ChatGPT connectors) are left out, and of its MCP settings `cwd` is kept (inside the plugin) while comments and timeouts are dropped.
- `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}` (or `${PLUGIN_ROOT}` and `${PLUGIN_DATA}`) are replaced in hook commands, MCP and language server configs, and skill, command and agent text; hooks and stdio MCP and language servers also get them as environment variables.
- A plugin's `userConfig` declares settings it needs (`type`: `string`, `number`, `boolean`, `directory` or `file`; `title`, `description`, `default`, `sensitive`, `required`, `multiple`, `options`, `min`, `max`). `install` and `configure` ask for them; the answers go under `pluginConfigs` in the settings, except `sensitive` ones, which go to `~/.harness/plugins/secrets.json` (readable only by you). They replace `${user_config.<key>}` in hook commands and MCP and language server configs, and, unless sensitive, in skill, command and agent text, which the model reads; hooks and MCP and language servers get them as `CLAUDE_PLUGIN_OPTION_<KEY>` too. A required answer without a default that is missing makes the plugin load with a warning naming `harness plugin configure`; a `required: false` answer simply stays empty.
- Plugin agents get their `tools` as in Claude Code, where that list is all an agent gets: they may write (`bash`, `edit`, `write`) unless they say `permission: read-only`, and without `tools` they get every tool but the subagent ones. Frontmatter-less Codex agents default to read-only. Unlike your [custom agents](agent.md#subagents-and-worktrees), which stay read-only by default: you enabled the plugin, and its agents were written for these rules. Tools the harness lacks (`TodoWrite`, `NotebookEdit`) are skipped; `WebFetch` is `web_fetch` and `WebSearch` is `deepseek_search`. As plugins' skills, commands and agents name Claude Code's tools (`Task`, `Bash`, `Read`, …), the system prompt (a plugin agent's too) says which tool each name is here and which have no counterpart.
- Plugin MCP bundles (`.mcpb` and `.dxt`) and OAuth are supported. Duplicate plugin names produce an error on the later plugin (listed as failed); duplicate skill, command and agent names produce warnings. Dependencies, output styles, monitors, channels, themes, workflows, default plugin settings and ChatGPT connectors remain unsupported.
- `/plugins` (and the desktop app's plugins page under Settings) lists each plugin with what it adds, what was left out, or why it was not loaded. `harness --check-plugins` (with `--plugin-dir` too, to try a plugin you are writing) loads every enabled plugin without starting a session, starts their MCP servers, checks their language servers' commands, says what loaded, what was left out and why, and exits non-zero if a plugin or a server failed.
- `/reload-plugins` reads the settings again and loads the plugins, skills, commands, agents and hooks anew, with the plugins' MCP servers. A conversation keeps its tools and system prompt (the prompt cache's prefix), so they apply to the next one: at once if the conversation is still empty, else from `/clear` or `/resume` on. In the desktop app, saving plugins, skills or MCP servers calls `POST /api/extensions/reload`, which re-reads the settings, rebuilds skills/commands/agents/plugins and MCP servers and refreshes live tasks; providers reload live too. The sandbox and your own non-plugin MCP servers need a restart.
- Plugins run commands (hooks, MCP and language servers, `` !`` lines in their commands), so only your settings and the command line enable them, never the project.

## Installing a plugin from scratch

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

## Language servers

A plugin's language servers (Claude Code's `.lsp.json` format) give the model an `lsp` tool:

```json
{ "go": { "command": "gopls", "args": ["serve"], "extensionToLanguage": { ".go": "go" } } }
```

- Each takes `command`, `args`, `env`, `extensionToLanguage`, `initializationOptions` and `settings` (what it gets for `workspace/configuration`); `workspaceFolder` is accepted and ignored. Only the `stdio` transport is supported, and Claude Code's timeouts and restart settings are ignored. The command must be installed: `--check-plugins` says if it is not.
- A server starts the first time the tool asks about a file with one of its extensions, in the working directory, and stays up until the harness exits (or `/reload-plugins` replaces it). A server is keyed by server and working directory, so a worktree root gets its own. Its stderr goes to `$TMPDIR/harness-lsp-<server>.log`.
- The tool's operations are `definition`, `implementation`, `references`, `hover`, `symbols` (the file's outline), `workspace_symbols` (by `query`) and `diagnostics` (the errors and warnings in the file as it is on disk; the server is sent the file's new text first). Lines and columns count from 1, as `read` shows them.
- Like MCP servers, language servers run outside the [sandbox](permissions.md#sandbox); the tool checks the files it names against the sandbox's read rules. It counts as read-only, so read-only subagents get it.
