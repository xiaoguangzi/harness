# Settings reference

All configuration lives in `~/.harness/settings.json` (or `--settings FILE` / `$HARNESS_SETTINGS`):

```json
{
  "model": "relay-a/claude-opus-5",
  "effort": "high",
  "providers": { "relay-a": { "protocol": "anthropic", "base_url": "https://relay-a.example.com", "api_key": "${RELAY_A_KEY}" } },
  "mcpServers": { "exa": { "url": "https://mcp.exa.ai/mcp" } },
  "sandbox": { "enabled": true }
}
```

Every key is optional, and unknown keys are an error (the one exception is the legacy `desktop.tool_mode`, which is accepted and ignored). The file the desktop app saves is readable by its owner only.

## Keys

| Key | |
|---|---|
| `model`, `subagent_model`, `title_model`, `effort`, `max_tokens`, `context_window`, `providers` | models and [LLM gateways](#llm-gateways) |
| `advisor_model` | the [advisor](#advisor) the main model consults |
| `memory` | default `true`; `false` keeps [memory](agent.md#memory) and past conversation search out of new conversations |
| `git_status` | default `true`; `false` leaves out the [git snapshot](agent.md#project-notes) a conversation starts with |
| `code_mode` | default `true`; `false` takes away the `code` tool ([code mode](tools.md#code-mode)) |
| `chrome` | default `false`; `true` gives the model the `chrome_*` tools ([Chrome](tools.md#chrome)) |
| `deepseek` | `api_key` (may be a `${VAR}` reference) for the `deepseek_search` and `deepseek_fetch` tools; `DEEPSEEK_API_KEY` in the environment is the fallback, the settings win. The desktop app edits it under 设置 → DeepSeek. |
| `project_doc_fallback_filenames` | extra file names tried after `AGENTS.md` for [project notes](agent.md#project-notes); an empty array disables fallbacks |
| `worktree` | how worktrees are made ([worktrees](#worktrees)) |
| `mcpServers` | [MCP servers](tools.md#mcp-servers) |
| `sandbox` | the [sandbox](permissions.md#sandbox) |
| `permissions` | which tool calls ask first, or are refused ([permissions](permissions.md)) |
| `shell` | the environment of the model's commands: `snapshot`, `keep_env` ([CLI](cli.md#commands-environment)) |
| `hooks` | [hooks](hooks.md) |
| `statusLine` | the REPL's [status line](cli.md#status-line) |
| `ssh` | preconfigured remote shell targets ([SSH targets](#ssh-targets)) |
| `desktop` | desktop capability opt-ins ([Desktop settings](#desktop-settings)) |
| `desktopDisabledSkills`, `desktopDisabledMcpServers` | skills and MCP servers switched off in the desktop app only; the CLI configuration is kept |
| `enabledPlugins`, `extraKnownMarketplaces`, `pluginConfigs` | [plugins](plugins.md) |

### What is read from a project

No project configuration that could run code or loosen the sandbox is read (a project's `.mcp.json` included): a repository could otherwise send requests carrying your API keys to its own server, start MCP commands or hooks, or loosen the sandbox.

The project's `.harness/agents`, `.harness/commands`, `.harness/skills`, their `.claude/` counterparts and `.agents/skills` are still read. They only add prompts, except that a skill's or command's frontmatter can also declare hooks and `allowed-tools` / `disallowed-tools` (a skill's hooks run outside the sandbox once the skill is loaded), and a skill's `` !`command` `` lines run through the `bash` tool like the model's own commands, in the sandbox when it is on and under the permission rules. A project's `.worktreeinclude` is read only to choose gitignored files to copy into new worktrees. Plugins, whose hooks and MCP servers run commands, are enabled only in your settings or on the command line (`--plugin-dir`, `--plugin-url`).

Older versions read `~/.harness/providers.json`, `mcp.json` and `sandbox.json`, and a project's `.harness/providers.json`; the harness warns while they exist, and their contents go under the keys above (`default_model` is now `model`).

## LLM gateways

Declare gateways under `providers`. Each one speaks one protocol; models are addressed as `<provider>/<model>`.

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
| `protocol` | `anthropic` (`POST {base_url}/v1/messages`), `openai-responses` (also `openai`, `responses`; `POST {base_url}/v1/responses`) or `openai-chat` (also `chat-completions`, `openai-completions`, `chat`; `POST {base_url}/v1/chat/completions`); a `/v1` already in `base_url` is not doubled, and an endpoint path pasted at its end (`/v1/messages`, `/v1/chat/completions`, …) is removed before joining |
| `api_key` | sent as `x-api-key` (Anthropic) or `Authorization: Bearer` (OpenAI); override with `"auth": "bearer"` / `"x-api-key"` |
| `enabled` | default `true`; set to `false` to keep a provider and its models in the settings but stop using them in `/model`, the model picker and new requests. The desktop model settings have a switch for it and collapse the disabled provider's model list |
| `headers` | extra request headers. Requests carry `User-Agent: harness/<version>`, by which gateways that serve several agents (magpie, say) tell the harness's usage apart; a `User-Agent` here replaces it. For a proxy that wants the conversation ID, set a header to `{{session_id}}`; harness already sends `x-opencode-session` to official OpenCode Go endpoints |
| `max_tokens` | output cap: top level, per provider or per model (default `64000`) |
| `context_window` | context size in tokens for [compaction](agent.md#compaction). Model settings override provider settings, then global settings. The fallback is `200000` for every model |
| `effort` | top level or per model: `low`, `medium`, `high`, `xhigh` or `max`. Sent as Anthropic `output_config.effort` (only when the model's `thinking` is on), OpenAI Responses `reasoning.effort`, or Chat Completions `reasoning_effort`; `extra_body` still overrides it, e.g. `{"output_config": null}` for a model that takes no effort |
| `thinking` | per model, default `true`: for Anthropic, send `thinking` and `output_config`; set `false` for a model that takes neither |
| `extra_body` | merged into every request body, also per model; a `null` removes a default key, e.g. `{"thinking": null}` for a model without adaptive thinking, or `{"include": null}` for a gateway that rejects encrypted reasoning. On [advisor](#advisor) consultations, tool-related keys (`tools`, `tool_choice`, `messages`, `input`, `system`, ...) are stripped |
| `multimodal` | per model, default `true`: whether the model takes images and PDFs. When `false`, images/PDFs sent by the user are refused with a clear message, and images/PDFs a tool returns are replaced by text placeholders in the request. When adding a model in the desktop app, you can set its context window, output limit, thinking and multimodal support |
| `fallbacks`, `eager_input_streaming` | Anthropic only. Both default off |
| `tool_result_media` | Anthropic only. Enable to embed images and PDFs in `tool_result`. By default they follow the tool results in the same message |
| `prompt_cache` | Anthropic cache breakpoints default to on for the system prompt and conversation. OpenAI Responses and Chat Completions send the conversation ID as `prompt_cache_key` only when enabled |
| `prompt_cache_ttl` | Anthropic cache lifetime after last use, `5m` (default) or `1h` |
| `gzip` | enable gzip for request bodies of at least 1 KiB (skipped when compression does not shrink the body). Off by default |
| `tool_search` | Anthropic only. Enable [deferred tools](tools.md#deferred-tools) when MCP definitions reach a tenth of the context window. Off by default |
| `models` | per-model overrides; listed models show in `/model` and Tab completion |
| `sync` | which of the gateway's models `harness provider sync` lists: `{"include": [...], "exclude": [...]}`, patterns where `*` is any run of characters (`/` included) and `?` one, case ignored; a model is taken when it matches an `include` pattern (any, without one) and no `exclude` pattern. The command's `--include` / `--exclude` save it |
| `price` | optional per-model USD rates per million tokens for `/usage`, e.g. `{"input": 1.25, "output": 10}`. Omitted `cache_read` and `cache_write` rates use `input`. Models without a price only report tokens |

A request that fails in passing (a connection that fails or drops, HTTP 408, 409 or a 5xx whose body does not say "overloaded", a response that breaks off) is sent again up to 3 times, after 1, 2 and 4 seconds; an overloaded or rate-limited API (HTTP 429 or 529, a 5xx whose body mentions "overloaded", or such an error in the stream) up to 10 times, the wait doubling up to a minute, about five minutes in all. Each wait is shortened by up to a quarter at random, so that many clients failing at once do not all retry at once. A numeric `retry-after` (or `retry-after-ms`) header sets the wait instead; one over 10 minutes means the request is not retried at all. Each retry shows as `↻` with its reason in the REPL, as a `warning:` on stderr when output is redirected, and as a `retry` event in `stream-json`.

`${VAR}` / `${VAR:-default}` expand from the environment in `base_url`, `api_key` and `headers`. A spec without a known provider prefix is a model on the current provider, so gateway model names containing `/` (such as `openai/gpt-5`) also work; a prefix counts only when that provider is configured and enabled.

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

`add` on an existing provider changes only what its options give (with no options, it asks again, Enter keeping each value). The key is stored as typed, so `${VAR}` (in single quotes on the shell) keeps it out of the file; `--api-key ''` stores none. When there is no working default model, `add` makes its first model the default. Each change says when the setup cannot be used yet, for example without a default model. Removing a provider also unsets `model`, `subagent_model`, `title_model` and `advisor_model` when they named it. (`harness providers`, `remove` as `rm` and `model remove` as `model rm` are accepted aliases.)

`sync` asks the gateway for its models (`GET {base_url}/v1/models` with the provider's key and headers, page by page where it pages them as the Anthropic API does) and makes them the provider's listed models: a model already listed keeps its settings, one without a `context_window` gets the one the list gives (`context_window`, `context_length`, `max_input_tokens` or `top_provider.context_length`) unless the provider sets one for all its models, and listed models the gateway no longer gives are taken off, with a warning when `model`, `subagent_model` or `title_model` was one of them. `--include` and `--exclude` (repeatable) filter the list and are saved as the provider's `sync`, so a later `sync` without them applies the same ones; a filter that leaves no model changes nothing. In the REPL, `/provider sync <name>` or the panel's *Sync models* does the same; the desktop settings panel has no sync, only model listing when adding a model.

A local gateway that pools several subscriptions and serves both protocols, such as magpie, is two providers on the same address, each syncing the models that suit its protocol:

```sh
harness provider add magpie --protocol anthropic --base-url http://127.0.0.1:3425 --api-key ''
harness provider sync magpie --exclude 'codex/*'
harness provider add magpie-openai --protocol openai-responses --base-url http://127.0.0.1:3425/v1 --api-key ''
harness provider sync magpie-openai --include 'codex/*'
```

In the desktop app, open **Settings → Models and services** to save a provider before adding any models. Click the trash icon beside a provider and confirm to remove its local settings, listed models and associated model selections across all projects (other providers keep their copies of the same model IDs; remove environment providers through their environment variables). Use the pencil beside a provider to change its protocol, URL, authentication, API key or custom headers: the name stays fixed so model references remain valid, leave a stored key or header value blank to keep it, and re-enter or remove the old credentials if the scheme, host or port changes.

### Model panel

Switch models mid-conversation with `/model <provider>/<model>`, or run `/model` without arguments to open the model panel. Its first row shows the main model and the subagents' default: Tab switches which of the two the list sets, ↑/↓ selects a model (with more models than fit, typing filters; Enter takes the highlighted model, filtering alone changes nothing), and ←/→ adjusts the shared session effort (`auto`, `low`, `medium`, `high`, `xhigh`, `max`). Under the list the panel shows the effort, the protocol and the configured context/output limits. Enter applies all previewed changes to this session; Esc cancels them. Subagents can follow the main model or use a separate default; agent-specific models still take priority and existing children keep their original model. Redirected input still prints providers, models and effective settings. `/effort <level>` changes the effort for the rest of the session (kept across `/model`), and `/effort auto` goes back to the configured one.

The history is kept in Anthropic form and converted for OpenAI: Responses uses `function_call` / `function_call_output`, `input_image`, `input_file`, stateless requests (`store: false`) and replays reasoning items from their encrypted content (or plain reasoning when no encrypted item is available); Chat Completions uses `tool_calls` / `tool` messages, `image_url`, `file`, and replays same-source `reasoning_content` or `reasoning` on assistant messages. Model-bound blocks (Anthropic thinking, OpenAI reasoning) are only sent back to the model that produced them. Subagents can use a different gateway through `subagent_model` or an agent's `model`.

## Advisor

The main model decides when to call the `advisor` tool for an independent opinion. The advisor can use the same model or a different provider and protocol. The main model must support tool calling.

In the desktop app, choose an enabled model in **Settings → Models and services → Advisor model** or select **Off**. In the CLI, open `/advisor`, save a choice with `/advisor review/critic`, or turn it off with `/advisor off`. You can also set `"advisor_model": "review/critic"` in settings. The `--advisor` flag takes precedence over `HARNESS_ADVISOR_MODEL` and settings. Use a full `provider/model` ID: a bare name is still accepted and resolved on the main model's provider. There is no provider-level `advisor` key; the settings schema has no such field, and a settings file that carries one fails to parse as an unknown key.

Each consultation sends a single independent request with advisor instructions, a question and optional context chosen by the main model. History is never attached automatically. The selected context can contain project data, so choose a provider you trust with it. The advisor has no tools and cannot edit files, run commands or delegate. Advice or an error returns as a tool result. `/usage` attributes tokens to the model that handled the request. Consultations are never retried, and with the sandbox on and `network` off they are refused.

## Worktrees

A `worktree` section controls the git worktrees [subagents](agent.md#subagents-and-worktrees) and desktop tasks can work in:

```json
{
  "worktree": {
    "root": "~/.harness/worktrees",
    "base_ref": "head",
    "copy": [".env", ".env.local"],
    "symlink_directories": ["node_modules"],
    "setup": ["npm ci"],
    "auto_isolation": "off",
    "auto_limit": 8,
    "timeout_ms": 60000
  }
}
```

| Key | |
|---|---|
| `root` | default `~/.harness/worktrees`; `~` and `${VAR}` are expanded, and a relative path is from the directory the harness started in |
| `base_ref` | `head` (default) or `default` (`origin/HEAD`, falling back to `HEAD`) |
| `copy` | gitignored files to copy from the main checkout (a repository's `.worktreeinclude` adds its own) |
| `symlink_directories` | directories to symlink from the main checkout |
| `setup` | commands run with `sh -c` in the new worktree's root, outside the sandbox like hooks; they get `HARNESS_WORKTREE`, `HARNESS_WORKTREE_BRANCH` and `HARNESS_MAIN_CHECKOUT` in the environment. A setup failure fails the worktree's creation |
| `auto_isolation` | default `off`; `conflict` or `always` gives any subagent or desktop task that may write files an automatic worktree (branch `harness/auto-<id>`) — in `conflict` only when another writer is already working in the main checkout. When automatic isolation is not possible (not a repository, no `HEAD`, a dirty tree, creation failed) work falls back to the main checkout with a notice |
| `auto_limit` | how many automatic worktrees may exist at once, default 8; the next request is refused |
| `timeout_ms` | bounds creating a worktree plus running `setup`, default 60000, clamped to 100–600000 |

Each worktree gets its own branch named after the worktree and is removed when whatever used it ends without changes (sibling cleanup on the next start or creation sweeps leftovers). `--worktree[=NAME]` on the CLI and `isolation: "worktree"` in the agent call or agent definition ask for one explicitly; `POST /api/tasks` accepts `isolation: "worktree" | "current" | "none"` and `worktree: bool`.

## SSH targets

```json
{
  "ssh": {
    "targets": {
      "build": { "host": "build.example.com", "user": "alice", "directory": "/srv/project" }
    }
  }
}
```

`host` and `directory` (absolute) are required; `user`, `port` and `identity_file` (absolute or `~/...`) are optional. Up to 64 targets, names matching `[A-Za-z0-9_-]{1,64}`. The `ssh` tool requires Bash on the remote host, previously trusted host keys and noninteractive key or agent authentication. It uses fixed OpenSSH options with strict host-key checking and no forwarding; the local command sandbox also constrains the SSH client. It provides no remote sandbox, file synchronization or detached-process recovery. Cancellation closes the connection, while detached remote processes may continue. The tool serializes on a resource named `ssh:<target>`.

## Desktop settings

| Key | |
|---|---|
| `chrome` | automatic access to the user's Chrome for the desktop app; inherits the user-level `chrome` switch when unset, off by default |
| `skills`, `mcp`, `subagents`, `plugins` | desktop capability switches: `subagents` defaults to `true`, the others to `false`. Plugin loading only brings in the declarative parts (skills, commands, agents); plugin hooks, MCP/LSP servers and `bin/` stay off |
| `full_access` | default `false`: run the model's Bash and SSH commands and edits without asking, as the CLI does; the `permissions` rules still hold. When `false`, every Bash and SSH call asks |

See [desktop.md](desktop.md) for what these switches do in the app. Skills a desktop workspace switched off are listed in `desktopDisabledSkills`, MCP servers in `desktopDisabledMcpServers`.
