# Tools

What the model can call, beyond the file tools and `bash` covered in [CLI](cli.md) and [permissions](permissions.md).

## Attaching files with `@`

Mention a path with `@` and its contents are attached to your message, so the model sees them without a tool call:

| Mention | Attaches |
|---|---|
| `@src/main.rs` | the file, line-numbered (first 2000 lines) |
| `@src/main.rs#L10-20` / `#L10` | just those lines |
| `@src/` | a directory listing (up to 500 entries, then "N more entries") |
| `@screenshot.png` (png/jpg/jpeg/gif/webp) | the image |
| `@spec.pdf` | the PDF as a document (up to 20 MB) |
| `@report.docx` / `@budget.xlsx` / `@deck.pptx` | line-numbered extracted text (headings, paragraphs, tables, cells with formulas and cached values, slides with charts and notes) |
| `@"name with spaces.txt"` | quoted paths |

Text files over 1 MiB are refused with a message saying so; the 2000-line cut still applies to large text files under that size. Parse rules: `@` in the middle of a sentence or an e-mail address is left alone, trailing punctuation is not part of the path, and only paths that exist are attached. Mentions are not checked against the sandbox or the permission rules; the model's own reads are.

Office files (Word, Excel, PowerPoint, plus the legacy and OpenDocument formats `.doc`/`.xls`/`.ppt`/`.odt`/`.ods`/`.odp`/`.rtf` and the macro/template variants `.docm`/`.dotx`/`.dotm`/`.xlsm`/`.xltx`/`.xltm`/`.pptm`/`.potx`/`.potm`/`.ppsx`/`.ppsm`, converted with LibreOffice when it is installed and the sandbox is off — under the sandbox convert them through `bash` first) are read by the native extractor in `read` as well, with the same line numbers and `offset`/`limit` paging; they are not marked as read for `edit`/`write`. For creating, editing and verifying `.docx`, `.pptx`, `.xlsx` and `.pdf` deliverables, harness provides a built-in `office` authoring and verification tool, a managed LibreOffice-based runtime (`harness office …`), authoring skills (`harness office install-skills`), and the same authoring server over MCP (`harness office-mcp`).

A PDF over 20 MB, or a PDF read on a model whose `multimodal` is off, falls back to text extracted with `pdftotext` (Poppler must be installed). Attachments larger than the limits above are refused, not truncated.

## Pasting images

In the REPL, Ctrl+V pastes the image in the clipboard, such as a screenshot. It is Ctrl+V on macOS too, because Cmd+V belongs to the terminal, which only pastes text. The image shows in the prompt as `[Image #1]` and goes with the message as long as that placeholder is still in it, so deleting the placeholder drops the image. Numbers carry on through the conversation, so a later message can refer back to `[Image #1]`. Files copied in Finder or a file manager are pasted as `@` mentions of their paths instead, and when the clipboard has no image, a note under the prompt says so.

On macOS the clipboard is read through `osascript` (any image type an app puts there). An image whose long edge is over 2576 pixels is scaled down to that, since the API would scale it down anyway, and one still over 3.75 MB (5 MB in base64, the API's limit) is sent as a JPEG. On Linux, `wl-paste` or `xclip` supply PNG, JPEG, GIF or WebP images as they are, up to the same limit; the clipboard tools are killed after 5 seconds, and on Wayland `WAYLAND_DISPLAY` or `DISPLAY` must be set.

## Web pages

`web_fetch` reads a public web page for the model (documentation, an issue, what an error means), as Claude Code's `WebFetch` does, though it returns the page itself rather than a small model's answer about it. HTML becomes Markdown with the page's title first, leaving out scripts, styles, images, navigation and footers; other text (JSON, plain text, XML) comes as it is, and anything else (an image, a PDF) is refused. Text is decoded in the charset the response or the page names (GBK, Shift_JIS, …), UTF-8 if none. An `http` URL is fetched over `https`. A redirect on the same site is followed, up to 5; one to another host is not, and the model is told where it goes, to fetch that if it wants. A page over 40,000 bytes comes back as its start and end with the whole in a file, as [large outputs](cli.md#large-outputs) do; one over 10 MB is cut off. Requests time out after 30 seconds.

- It fetches public addresses only: not `localhost`, names without a dot, `.local` names or loopback, private, link-local and shared (100.64/10) addresses, nor a public name that resolves to one, checked before each request and each redirect. That keeps the model from reaching the desktop API server or another service on your machine or network through it, with two limits: the connection looks the name up again, so a name that changes its answer in between gets through, and behind a proxy that resolves names itself (a TUN proxy's fake-IP DNS, which answers 198.18.x.x for every name) the real address is not seen here.
- It changes no file, but a URL can carry data out, so it is not a read-only tool: in `default` mode it asks, read-only subagents do not get it, and plan mode asks for it too (it is research) rather than refuse it. Rules name domains, as in Claude Code: `WebFetch(domain:docs.rs)`, `WebFetch(domain:*.github.com)`; allowing it for the session suggests the page's domain.
- With the [sandbox](permissions.md#sandbox) on and `network` off, it refuses to fetch, as commands could not either.

`deepseek_search` and `deepseek_fetch` use DeepSeek's native Search & Fetch API instead: search returns structured results, and fetch returns DeepSeek's extracted page content. Both are shared built-ins in the CLI and desktop tool registry, also offered directly inside [code mode](#code-mode) scripts when the key is set; they do not replace `web_fetch`. When the key is configured, the system prompt makes `deepseek_fetch` the first choice for a user-provided public URL or article, and `web_fetch`'s own description says to prefer `deepseek_fetch` when available and to use `web_fetch` for raw JSON or plain text or when extraction fails. Their key is its own setting, apart from the model's providers: `"deepseek": { "api_key": "…" }` in the settings file — the desktop app edits it under 设置 → DeepSeek — which may hold a `${VAR}` reference, or `DEEPSEEK_API_KEY` in the environment, the settings winning. In particular, do not put the secret in a shell command the model can see; neither way reaches it. The tools time out after 45 seconds and respect the sandbox's network setting.

## Chrome

`harness --chrome` (or `"chrome": true` in the settings; `--no-chrome` leaves them out for one run) gives the model the `chrome_*` tools, which work in your own Chrome through an extension, the way Claude in Chrome does. A browser started for automation (a debugging port, Puppeteer, `chrome-devtools-mcp`) has a new profile without your sign-ins, automation flags and `navigator.webdriver`, and many sites turn it away or keep asking it to prove it is human; since Chrome 136 a debugging port cannot be opened on your default profile at all. Through the extension the model uses the browser you already run: your profile, sign-ins, fingerprint and network.

```sh
harness chrome install      # write the extension, register this harness as its native host
harness chrome status       # what is installed, and whether a browser is connected
harness chrome uninstall
```

`install` writes the extension to `~/harness-extension` and registers the native messaging host with the Chromium browsers it finds (Chrome and its Beta, Dev and Canary channels, Chromium, Edge, Brave, Vivaldi, Arc; macOS and Linux). Then, once per browser: open `chrome://extensions`, turn on "Developer mode", click "Load unpacked" and choose that directory. The extension connects by itself from then on, whenever the browser runs. Run `install` again after moving the `harness` binary, and after an upgrade when `status` says the extension is not this harness's version (then click the extension's reload button).

Each extension installation has a stable instance id (see it with `/chrome`). A conversation automatically pins its first call when exactly one compatible instance is connected. If several are connected, `/chrome` lists them and the first browser action fails safely until you choose one with `/chrome select <instance>`. `/chrome reconnect` reconnects only to that conversation's pin. A lost request is never replayed: a sent action may already have taken effect, so inspect the page before retrying. In the extension popup, explicitly share a regular HTTP(S) tab with a conversation; conversations otherwise see only their own tabs.

| Tool | |
|---|---|
| `chrome_tabs` | the tabs the tools reach, with their ids |
| `chrome_navigate` | open a URL in a tab or a new one (behind the tab you are looking at) and wait for it to load; `back`, `forward`, `reload` |
| `chrome_close_tab` | close one of the tabs this conversation opened (a tab you shared from the popup is never closed) |
| `chrome_read_page` | the page as a list of elements with refs (`link "Sign in" [ref_<document>7] href="/login"`): what can be acted on, everything, or the visible text alone; `query` filters (`a\|b` for either), `ref` reads a subtree. What only a click handler makes active (a custom dropdown's options) is marked `clickable`; text drawn with the page's own font from private-use code points (prices some sites scramble) gets a note |
| `chrome_screenshot` | what the tab shows, or a region of the last screenshot enlarged (the answer gives the formula back to the whole screenshot's coordinates) |
| `chrome_computer` | mouse and keyboard, by ref or by screenshot coordinates: clicks, hover, drag, `type`, `key` (`ctrl+a`, `Down Down Enter`), `scroll`, `scroll_to`, `wait` |
| `chrome_form_input` | set a field's value by ref: text, a checkbox, a select's option |
| `chrome_wait_for` | wait until a locator, ref or visible text appears (or disappears), `timeout_ms` up to 30000 |
| `chrome_javascript` | run JavaScript in the page and get its value; top-level `await` works and a promise it ends with is awaited, a rejection being an error |
| `chrome_console` | what the page logged, and its uncaught exceptions |

- **Only the "harness" tab group.** The tools reach the tabs in a tab group named `harness` and no others: `chrome_navigate` makes the group with the first tab it opens, and you can drag a tab into it to hand that page over, or out of it to take it back. Only `http` and `https` pages are opened; browser pages (`chrome://…`) and the Web Store stay closed to extensions.
- **How it is wired.** The extension asks Chrome for the native messaging host `com.harness_agent.chrome`, and Chrome starts the `harness` binary for it. That host listens on a Unix socket in `~/.harness/chrome/run/` and passes requests from harness processes to the extension and the answers back, so several conversations and `harness` processes share one browser. A process must first give the token the host wrote next to its socket (both readable by you only), and the [sandbox](permissions.md#sandbox) hides that directory from the model's commands: they reach the browser only through the tools, with their permission checks.
- **What attaches the debugger.** Reading a page and filling in fields run in the extension's isolated world and need none. Mouse and key events (real ones: `isTrusted`, as a site expects), screenshots, `chrome_javascript` and `chrome_console` go through `chrome.debugger`, attached to that tab when first needed and let go after it was left alone for a minute. Attaching turns on focus emulation, so a tab behind another takes input and draws as if it were in front: the model works in its tabs while you stay on yours. While it is attached Chrome shows its "harness started debugging this browser" bar; "Cancel" there detaches, and the next call that needs the debugger is refused once, telling the model you stopped it. The `Runtime` domain, whose side effects scripts have been able to notice, is on only for the moment `chrome_console` reads the log. Nothing is added to the page's DOM or its own scripts, and the extension exposes no files to pages, so a site cannot probe for it.
- **It is your browser, not an invisible one.** What this takes away is what marks an automated browser. A site that scores behaviour (how fast and how regularly things are clicked) can still challenge you, and whatever the model does there, it does as you: the system prompt tells it to ask before anything that cannot be undone on your behalf.
- **[Permissions](permissions.md).** `chrome_tabs`, `chrome_read_page`, `chrome_screenshot`, `chrome_wait_for` and `chrome_console` only look, so they run without asking and read-only subagents get them; the others change things: they ask in `default` mode and are refused in plan mode. `chrome_navigate` reaches the network like `web_fetch`, so plan mode asks for it too, and its rules name domains: `chrome_navigate(domain:docs.rs)`, `chrome_navigate(domain:*.github.com)` (allowing it for the session suggests the page's domain). Rules for the other tools name them as they are (`chrome_computer`). With the sandbox on and `network` off, the tools refuse to run, as `web_fetch` does.
- Calls on the same tab run in order; independent tabs may run concurrently. `type` inserts ordinary text in one batch, so use `key` when a page needs individual key events.
- A screenshot is scaled to at most 1568 pixels on its longer side and about 1.15 megapixels (JPEG), what the model sees without it being scaled again; coordinates the model gives are converted back. A tab its window does not show is captured where it is: focus emulation keeps it drawing, and a page that stopped drawing is nudged with a tiny screencast; only where that fails is it brought to the front for the capture, and the tab you had in front put back.
- A page longer than 50,000 bytes comes back as its start and end with the whole in a file, as [large outputs](cli.md#large-outputs) do, so the model can `grep` it for an element.
- A dialog the page opens (`alert`, `confirm`, `prompt`, leaving a page with unsaved changes) is accepted while the debugger is attached, and the next result says so; otherwise it waits for you in the tab, and the call times out saying a dialog may be open.
- Not there: reading frames from another site (same-site frames and open shadow trees are read), file uploads, the network log (`performance.getEntriesByType("resource")` through `chrome_javascript` gives most of it), recording, and Windows.

## Code mode

The model has a `code` tool too, unless the settings say `"code_mode": false`: it writes JavaScript that calls its other tools as async functions, so a chain or fan-out of calls takes one round trip, and only what the script prints and its last value come back to the model rather than every tool result.

```js
const files = await tools.grep({pattern: "oldName", path: "src"});
await Promise.all(files.map(path => tools.edit({path, old_string: "oldName", new_string: "newName", replace_all: true})));
({files, check: $`cargo check`.nothrow()})
```

**Which tools the model sees.** Commands (`bash`, `bash_output`, `kill_shell`), file changes (`edit`, `write`) and several other tools (`ask_user_question`, `skill`, `advisor`, `tool_search`, `browser`, the memory tools, `deepseek_search` / `deepseek_fetch` when a key is set, and every `chrome_*` tool) are offered directly to the model and are also callable from scripts. The subagent tools (`agent`, `message_agent`, `stop_agent`) and `wait_tasks` are offered directly only and cannot be called from a script. `read`, `grep`, `glob` and the rest are offered through `code` only, except to an agent without `bash`, which has the first three directly too. The list does not change when a script fails: other tool definitions would lose the prompt cache of the whole conversation.

**What a script has.**

- `tools.name(input)` takes the input of a direct call. The `code` tool's description gives the TypeScript signature of each tool that is not offered directly, with what it returns; `ALL_TOOLS` lists `{name, identifier, signature, description, input_schema}` for all of them, for when there are too many MCP tools to describe. `tools` also exposes camelCase and snake_case aliases and `view` / `views` / `search`.
- `read`, `glob`, `grep`, `bash`, `edit`, `write`, `deepseek_*`, `web_fetch` and `wait_tasks` can also be called positionally, e.g. `read(path, offset, limit)` or `bash(command)`.
- ``$`git log -n ${count} -- ${path}` `` runs a command through `bash`. Each value becomes one quoted argument (an array several), so it cannot change the command. It resolves to `{stdout, stderr, exitCode, ok}` and throws on a nonzero exit unless `.nothrow()` is added; `.text()`, `.lines()`, `.json()` and `.timeout(ms)` work as well. A call that was denied or timed out always throws.
- `view(path, offset = 1, limit = 200)`, `views([...])`, `search(pattern, path = ".", context = 2, head_limit = 80)` and `glob(pattern, path = ".", head_limit = 100)` are short forms of the lookups. `views` gives an array, with the error of a file it could not read in its place.
- `glob` gives an array of paths, `grep` an array of paths, an object of counts (`count`) or the lines as text (`content`), `tools.bash` the output (`""` when there is none), and an MCP tool its structured content if it has any. When a listing is cut short (1,000 paths and 500 lines by default), the model is told so whatever the script prints. If a hook changed the output, the script gets the hook's text.
- `showMedia(name, input, indices)` re-runs a tool call and returns that result with the chosen images and PDFs attached (no indices means all of them), up to 8 images and 4 PDFs; an ordinary `tools.*` call returns no media, and a result with media says how many more there were.
- `print` / `console.log` add to the result, and the last expression's value ends it, with the promises in it awaited. Text of several lines is shown as it is rather than as escaped JSON.
- `setTimeout`, `clearTimeout` and `sleep(ms)`. There are no Node or browser APIs, file system or network.

**How it runs.**

- Scripts run in a QuickJS interpreter built into the harness, one persistent context per conversation (and per subagent), on a thread of its own, with 256 MB of memory at most. Top-level variables and functions stay for the next script: `let` and `const` become `var`, so a name can be declared again. A script that `return`s, or declares a `class` again (which is retried in a fresh scope), leaves nothing behind. `/clear` and `/resume` start a new context. Scripts run one at a time, in the order they were called.
- Every call a script makes runs as the model's own would: input normalized, PreToolUse hooks, [permissions](permissions.md) (an ask rule still asks), the workspace and file guards, `/rewind` checkpoints, PostToolUse hooks. The REPL and the desktop app show each one as they show a direct call; the `description` the model gives labels the `code` call, which itself needs no permission. A hook that stops the turn stops the script and then the turn. The calls are not in the conversation's history, so a resumed conversation shows only the `code` call.
- A subagent's `code` calls only the tools that subagent has, and a read-only subagent gets it only as a read-only tool.
- A script that fails says which of its changes had already succeeded, so that they are not made twice. A syntax error shows the line it is on.
- Tool output reaches the script whole (up to 8 MB), not shortened as [large outputs](cli.md#large-outputs) are for the model. The script's own result is shortened past 36,000 bytes. Directory instructions found by nested reads accompany even a filtered result.
- `timeout_ms` (default 120000, clamped to at most 600000) bounds the script's own execution and its timers, not the time it waits for tool calls. Calls a script started that are still running when it ends are not cancelled and their results are not returned with the script's output: a diagnostic lists the calls without a JS reply, with the first 512 bytes of any failures.

## MCP servers

Declare servers under `mcpServers` in the [settings](settings.md), in the same shape as Claude Code's `.mcp.json`. A project's `.mcp.json` is not read; copy the servers you want into your settings.

```json
{
  "mcpServers": {
    "fs": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
    "remote": {
      "type": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer ${API_TOKEN}" }
    }
  }
}
```

- Transports: `stdio` (default when `command` is set) and streamable `http` (default when `url` is set), via the official Rust SDK [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk). A stdio server may set `cwd`, the directory it runs in.
- For remote OAuth, run `harness mcp login NAME` and open the printed URL. The PKCE callback listens on loopback. Private grants in `~/.harness/oauth/` refresh automatically. Use `harness mcp status NAME` or `harness mcp logout NAME` to inspect or remove the local login. Plugin server names use `plugin:PLUGIN:SERVER`.
- Server configuration supports `oauth` (`true`, or `{clientId, callbackPort, resource, scopes}`), `oauth_resource`, `scopes`, `headersHelper`, `enabled_tools`, `disabled_tools`, `alwaysLoad`, and approval modes: `default_tools_approval_mode` and per-tool `tools.<tool>.approval_mode` with `auto` (follow permission rules and mode), `prompt` (always ask), `writes` (ask unless the tool sets `readOnlyHint`) or `approve` (run without asking, not in plan mode). Missing environment variables are reported. Rules and hooks can use the full name of a shortened tool.
- `${VAR}` / `${VAR:-default}` are expanded from the environment in the transport strings (`command`, `args`, `env`, `cwd`, `url`, `headers`), `oauth_resource` and `oauth.client_id`; a `${VAR}` without a default that is unset makes the server fail validation.
- Servers connect concurrently at startup, in the background: the REPL is ready at once (the banner says how many are connecting), and its first request waits for them, so a conversation has the same tools, and the prompt cache the same prefix, from the start. One-shot mode and the desktop app wait before starting. A server that fails is reported and skipped; `/mcp` shows how long each took. The CLI gives each server 30 s to connect and 30 s for `tools/list`; the desktop app gives each server one 8-second budget covering initialization and tool discovery, retaining the failure status and cleaning up its stdio process on timeout. A tool call times out after 600 s.
- In the desktop app, servers load only when `desktop.mcp` is enabled (default off) and not listed in `desktopDisabledMcpServers`; plugin servers need plugin loading (off by default).
- A connection that is lost (the server exited, or an HTTP session expired) is opened again on the next call, with the tools as first listed. A call the loss cut short is repeated only if the tool is read-only (`readOnlyHint`); otherwise the model is told it may already have taken effect. After a failed reconnect, calls fail at once for 10 seconds before it is tried again.
- `/reload-plugins` keeps the plugins' servers whose config did not change running, rather than starting them again.
- Tools are exposed as `mcp__<server>__<tool>`. Names are sanitized to `[A-Za-z0-9_-]`, and a name over the API's 64 characters is shortened from the server's end and ends in a hash of the whole, so a server's tools keep apart. Text, embedded text resources and PNG/JPEG/GIF/WebP images are passed back to the model; output over 100,000 bytes is spilled as [large outputs](cli.md#large-outputs) describe.
- A stdio server's stderr goes to `$TMPDIR/harness-mcp-<server>.log`.
- `"alwaysLoad": true` keeps a server's tools loaded even when the others are [deferred](#deferred-tools).
- A long-running write task returned by an MCP server is hosted by the conversation as `mcp_N` and appears in `/tasks`, the runtime snapshot and the activity menu ([runtime](cli.md#runtime-and-scheduling)).

### Deferred tools

Many MCP tools can take much of the context before any work starts. Once their definitions (and the `chrome_*` tools', except `chrome_tabs`) would take a tenth of the context window, and the provider has `tool_search` on, a conversation defers them, as Claude Code does: they are sent with `defer_loading`, so the API leaves their descriptions and schemas out of the context, and the model is told only their names, in a `<deferred-tools>` message. It loads the ones it needs with the `tool_search` tool (`ToolSearch` to hooks): by name (`select:mcp__gh__create_issue,mcp__gh__list_issues`), by prefix (`mcp__gh`), or by keywords (`github issue`, `+slack send` to require `slack` in the name). `max_results` defaults to 5. The search runs locally, and its result is `tool_reference` blocks, which the API replaces with the full definitions; the tool list never changes, so the prompt cache keeps its prefix.

- Deferring needs an Anthropic provider with `tool_search: true`, and stops for that (base URL, model) if the API refuses it. The conversation decides once, before its first request, and keeps to it until `/clear`; a resumed or forked conversation that deferred tools goes on doing so. Subagents decide for their own tools.
- The model is told again when the deferred tools change and after a compaction, with the tools it had loaded, to load again.
- Without `defer_loading` (an OpenAI provider, or after a provider refused it), every tool is sent in full and what `tool_search` loaded is told as text, so a conversation carries on across `/model` switches.
