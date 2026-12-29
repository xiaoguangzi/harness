//! System prompts.
//!
//! The main agent's prompt is the template in `system.md`, with a section
//! describing the tools actually registered, one describing the environment,
//! the project's `AGENTS.md` and the list of memories. It is built once per conversation, so it
//! stays a stable prompt-cache prefix.

use std::collections::BTreeSet;
use std::path::Path;

use crate::subagent::AgentDef;
use crate::tools::ToolRegistry;

const TEMPLATE: &str = include_str!("system.md");
/// What `/init` asks the model to do.
const INIT: &str = include_str!("init.md");
/// How much of `AGENTS.md` goes into the prompt, in bytes; the model reads
/// the rest itself.
const NOTES_LIMIT: usize = 40_000;
/// The same for `~/.harness/AGENTS.md` and a subdirectory's `AGENTS.md`.
const OTHER_NOTES_LIMIT: usize = 20_000;

/// What every subagent is told of its place.
const REPORT: &str = "You are a subagent: another agent gave you this task and goes on with your report. Your last message is \
    the report, and all it sees of your work, so put everything it needs there and nothing about how you went along. You \
    cannot ask in between. If a decision is missing or something blocks you, do what you can and end with the question: \
    you may be continued with the answer. A message from that agent while you work changes or adds to your task.";

/// Tool definitions already carry usage, parameters and examples. Only
/// include guidance here that spans tools or depends on the session.
const CHROME: &str = "When available, Chrome uses the user's signed-in profile. Use only tabs opened here or explicitly shared. \
    If multiple browsers are connected, wait for selection. Ask before sending, buying, deleting or changing an account. \
    Recheck stale targets. Verify outcomes after dispatch or a disconnect before retrying.";

pub fn main(tools: &ToolRegistry) -> String {
    main_prompt(tools, false)
}

fn main_prompt(tools: &ToolRegistry, plugin: bool) -> String {
    let aliases = plugin || tools.get("skill").is_some() || tools.get("agent").is_some();
    let prompt = TEMPLATE
        .replace("{{tools}}", &tools_section(tools, aliases))
        .replace("{{environment}}", &environment(tools));
    prompt
        + &user_notes()
        + &project_notes(&crate::tools::workdir::get())
        + &crate::memory::section(tools)
}

/// The project coordinator's prompt: it dispatches every piece of work to
/// sessions in its project instead of doing the work itself.
pub fn orchestrator(tools: &ToolRegistry) -> String {
    let prompt = TEMPLATE
        .replace("{{tools}}", &tools_section(tools, false))
        .replace("{{environment}}", &environment(tools));
    format!(
        "{prompt}\n\n# Project coordinator
You are the coordinator of a project, not a worker. Never do the work yourself: do not edit files, run commands, \
or research a task directly. Handle requests to remember or forget something and to search project conversations directly with the memory_* tools, session_search and history_read. Every other task is dispatched to a session in this project with `session_create` \
(one session per independent piece of work); it returns at once and the session runs in parallel. Do not poll \
or wait: when a session's turn finishes, a `<session-notification>` report with its reply arrives in your inbox \
and starts a turn for you when you are idle. After dispatch, briefly tell the user what is running and end \
your turn. Never call `session_wait` after dispatch. Use `session_read` for a requested status update, \
`session_send` to follow up or steer a running one, and `session_stop` to cancel one. Only answer the user with \
plans, status and results collected from sessions. If the request is too vague to dispatch, ask the user first \
with `ask_user_question`.{}",
        crate::memory::section(tools)
    )
}

/// Instructions for an agent type selected to talk directly to the user.
pub fn as_main(def: &AgentDef, tools: &ToolRegistry) -> String {
    format!(
        "{}\n\n{}",
        def.instructions(),
        main_prompt(tools, def.name.contains(':'))
    )
}

/// The prompt `/init` sends, including any additional user instructions.
pub fn init(args: &str) -> String {
    match args.trim() {
        "" => INIT.to_string(),
        args => format!("{INIT}\nAlso: {args}\n"),
    }
}

/// Use the child's filtered registry. The built-in explorer only inspects local files
/// and skips user and project notes.
pub fn subagent(def: &AgentDef, tools: &ToolRegistry) -> String {
    let notes = if def.path.is_none() && def.name == "explore" {
        String::new()
    } else {
        user_notes() + &project_notes(&crate::tools::workdir::get())
    };
    format!(
        "{}\n\n{REPORT}\n\n{}# Environment\n\n{}{notes}",
        def.instructions(),
        tools_section(tools, def.name.contains(':')),
        environment(tools)
    )
}

fn tools_section(tools: &ToolRegistry, aliases: bool) -> String {
    let has = |name| tools.get(name).is_some();
    let mut lines = Vec::new();
    if has("session_create") || has("session_list") || has("session_send") {
        lines.push(
            "Choose between a subagent (`agent`) and a session (`session_*`): a subagent works for this \
             conversation and its report returns to this transcript — use it for parallel \
             research, audits, or isolated edits that serve your own task. A session is a separate visible \
             conversation in this project with its own transcript, model and sidebar entry, which the user can \
             open and steer — use `session_create` for an independent work item or project thread, not for a \
             quick helper step. `session_create` returns at once: a finished session reports back with a \
             `<session-notification>` in your inbox, like a background subagent. Never use a session to replace \
             doing your own work; never use a subagent to hand the user a separate task."
                .into(),
        );
    }
    if has("code") {
        lines.push(
            "Use `code` whenever a step takes more than one call: its scripts also reach tools that are not listed \
             directly. Do in one script what belongs together, such as a search and reading what it finds, or a set of \
             edits and their check, and return only what you need to see. For a single command or edit call the tool \
             itself."
                .into(),
        );
    }
    if has("read") && has("grep") {
        lines.push("Collect independent evidence together in one model round. Use a search result to select and read targeted excerpts in the same script when code is available. Stop when the evidence is sufficient. Keep dependent writes and their verification ordered.".into());
    }
    if has("grep") {
        lines.push(
            "For codebase questions start with one content search over the relevant directory, combining terms with `|`, \
             then read several line ranges in parallel. Prefer the search and read tools over shell equivalents: they \
             honour .gitignore and give line numbers."
                .into(),
        );
    }
    let search = has("deepseek_search");
    let fetch = has("deepseek_fetch");
    let configured = (search || fetch) && crate::tools::deepseek::active().is_some();
    if configured {
        if search {
            lines.push("DeepSeek web search is active and ready. Proactively call `deepseek_search` whenever the user asks about \
                current facts, recent releases, third-party libraries/APIs, error messages, or online docs—do not guess from stale memory. \
                Batch multiple queries with `Promise.all` in `code` when exploring several angles. Prefer primary sources.".into());
        }
        if fetch {
            lines.push("DeepSeek web fetch is active and ready. Proactively call `deepseek_fetch` on any user-provided public URL \
                or the top `deepseek_search` hits (in parallel with `Promise.all` in `code`) to verify details and cite the exact URL.".into());
        }
        lines.push("Send only public queries and URLs to DeepSeek. Never send secrets, private code or signed links.".into());
    } else if search || fetch {
        lines.push(
            "DeepSeek web tools have no key configured. Skip them unless the user configures one."
                .into(),
        );
    }
    if has("web_fetch") {
        lines.push("Use `web_fetch` for direct retrieval of public JSON or plain text, or when extracted page content is unavailable.".into());
    }
    if has("edit") || has("write") {
        lines.push(
            "Apply exact `edit` replacements (including `replace_all: true`) directly when you have the exact snippet: \
             a non-whitespace `old_string` is verified against the current file, so no prior `read` is required unless \
             a permission rule or hook applies to `read`. Attached @files count as read. Read the affected lines first \
             for a whitespace-only `old_string` or when the edit reports the file is unread or changed. Only full-file `write` \
             overwrites require reading the full file first."
                .to_owned(),
        );
    }
    let chrome = tools.names().any(crate::chrome::tools::is_tool);
    if has("browser") {
        lines.push("Use the built-in `browser` tool to open, show and test pages. For a static HTML file you create or the user wants to see, \
            call browser({\"action\":\"open\",\"path\":\"outputs/index.html\",\"visible\":true}) with its workspace path. \
            No file:// URL, shell opener or server is needed. For a running app use its HTTP(S) URL in `url`. \
            Verify rendering with snapshot or screenshot and leave the final tab visible.".to_owned());
    }
    if chrome && has("browser") {
        lines.push("Use chrome_* for the user's existing Chrome sign-ins, extensions or shared tabs. \
            You may use both in one task. Keep each tab and its element references in its original browser.".to_owned());
    }
    if chrome || has("browser") {
        lines.push("Respect explicit browser choices. A leading /browser or /chrome applies only to that request. \
            If the requested browser is unavailable, explain and ask before switching.".to_owned());
        lines.push(CHROME.to_owned());
    }
    let servers: BTreeSet<_> = tools
        .names()
        .filter_map(|name| {
            name.strip_prefix("mcp__")?
                .split_once("__")
                .map(|(server, _)| server)
        })
        .collect();
    if !servers.is_empty() {
        let names = servers.into_iter().collect::<Vec<_>>().join(", ");
        lines.push(format!(
            "Prefer matching MCP tools over shell workarounds. Connected servers: {names}."
        ));
    }
    if aliases {
        let pairs: Vec<_> = crate::extensions::hooks::ALIASES
            .iter()
            .filter(|(name, _)| has(name))
            .map(|(name, aliases)| format!("{}={name}", aliases.join("/")))
            .collect();
        if !pairs.is_empty() {
            lines.push(format!(
                "Claude Code aliases: {}. Skip TodoWrite and NotebookEdit.",
                pairs.join(", ")
            ));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("# Tools\n\n- {}\n\n", lines.join("\n- "))
    }
}

fn environment(tools: &ToolRegistry) -> String {
    let cwd = crate::tools::workdir::get();
    let git = cwd.ancestors().any(|dir| dir.join(".git").exists());
    let mut lines = vec![
        format!("- Working directory: {}", cwd.display()),
        format!("- Git repository: {}", if git { "yes" } else { "no" }),
        format!(
            "- Platform: {} ({})",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    ];
    if tools.get("bash").is_some() {
        if let Ok(shell) = std::env::var("SHELL")
            && let Some(name) = Path::new(&shell).file_name()
        {
            lines.push(format!(
                "- User's shell: {} (`bash` runs bash)",
                name.to_string_lossy()
            ));
        }
        let commands = crate::tools::bash::added_commands();
        if !commands.is_empty() {
            let shown: Vec<String> = commands.iter().take(30).map(|c| format!("`{c}`")).collect();
            let more = if commands.len() > 30 {
                format!(" and {} more", commands.len() - 30)
            } else {
                String::new()
            };
            lines.push(format!(
                "- Plugin commands on PATH: {}{more}",
                shown.join(", ")
            ));
        }
    }
    if let Some(sandbox) = crate::security::sandbox::active() {
        lines.push(format!("- Sandbox: {}", sandbox.prompt_note()));
    }
    // No wall-clock date here: the system prompt is the prompt-cache prefix
    // and must stay byte-identical across requests. Every user message
    // carries its own `<timestamp>` instead.
    lines.join("\n")
}

static GIT_STATUS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether conversations start with a snapshot of the git repository
/// (`"git_status": false` in the settings turns it off).
pub fn set_git_status(on: bool) {
    GIT_STATUS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Status lines of `git status` shown at most; Claude Code's limit is
/// counted in characters, this one in lines.
const GIT_STATUS_LINES: usize = 40;

/// A snapshot of the git repository at `dir` for the start of a
/// conversation, as Claude Code gives one: the branch, the changed files and
/// the latest commits. `None` outside a repository, or if git does not
/// answer within a few seconds. Git takes no index lock for it and runs no
/// fsmonitor program.
pub async fn git_status(dir: &Path) -> Option<String> {
    if !GIT_STATUS.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    async fn git(dir: &Path, args: &[&str]) -> Option<String> {
        let mut command = tokio::process::Command::new("git");
        command
            .args(["-c", "core.fsmonitor=false", "--no-pager"])
            .args(args)
            .current_dir(dir);
        command
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(3), command.output())
            .await
            .ok()?
            .ok()?;
        output.status.success().then(|| {
            String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_string()
        })
    }
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    let (status, log, main) = tokio::join!(
        git(dir, &["status", "--short"]),
        git(dir, &["log", "--oneline", "-n", "5"]),
        git(
            dir,
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]
        ),
    );
    let status = status.unwrap_or_default();
    let lines: Vec<&str> = status.lines().collect();
    let mut shown = lines
        .iter()
        .take(GIT_STATUS_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > GIT_STATUS_LINES {
        shown.push_str(&format!(
            "\n… and {} more (run `git status` to see them)",
            lines.len() - GIT_STATUS_LINES
        ));
    }
    let mut text = format!(
        "{}\nThe git status when this conversation started; it does not change as the conversation goes on.\n\n\
         Current branch: {branch}\n",
        crate::agent::GIT_STATUS_START
    );
    if let Some(main) = main.as_deref().and_then(|m| m.strip_prefix("origin/")) {
        text.push_str(&format!("Main branch: {main}\n"));
    }
    text.push_str(&format!(
        "\nStatus:\n{}\n",
        if shown.is_empty() { "(clean)" } else { &shown }
    ));
    if let Some(log) = log.filter(|l| !l.is_empty()) {
        text.push_str(&format!("\nRecent commits:\n{log}\n"));
    }
    text.push_str("</git-status>");
    Some(text)
}

/// The section with `dir`'s `AGENTS.md`, empty when there is none (or it is
/// blank). Past [`NOTES_LIMIT`] it is cut at a line, and the model is told
/// to read the rest itself.
fn project_notes(dir: &Path) -> String {
    if crate::util::bare() {
        return String::new();
    }
    let path = dir.join("AGENTS.md");
    let Some(shown) = notes_text(&path, "`AGENTS.md`", NOTES_LIMIT) else {
        return String::new();
    };
    format!(
        "\n\n# Project notes\n\nFollow `AGENTS.md` here unless it conflicts with user instructions.\n\n{shown}"
    )
}

/// The section with `~/.harness/AGENTS.md`, the user's notes for every
/// project, empty without one.
fn user_notes() -> String {
    if crate::util::bare() {
        return String::new();
    }
    let Some(path) = crate::util::harness_home().map(|dir| dir.join("AGENTS.md")) else {
        return String::new();
    };
    let Some(shown) = notes_text(&path, &format!("`{}`", path.display()), OTHER_NOTES_LIMIT) else {
        return String::new();
    };
    format!(
        "\n\n# User notes\n\n`~/.harness/AGENTS.md` applies across projects. User messages take precedence.\n\n{shown}"
    )
}

/// The notes of the subdirectory holding `path`, an `AGENTS.md` that
/// `read` shows the model with the first file it reads below it; `label`
/// is how the result names it.
pub fn directory_notes(path: &Path, label: &str) -> Option<String> {
    if crate::util::bare() {
        return None;
    }
    let shown = notes_text(path, &format!("`{label}`"), OTHER_NOTES_LIMIT)?;
    let dir = Path::new(label)
        .parent()
        .map(|d| d.display().to_string())
        .unwrap_or_default();
    Some(format!(
        "`{label}` applies under `{dir}/`. User instructions take precedence.\n\n{shown}"
    ))
}

/// `path`'s text in `<agents-md>` tags, `None` when it is missing or
/// blank. Past `limit` bytes it is cut at a line, with a note to read the
/// rest; `label` names the file in that note.
fn notes_text(path: &Path, label: &str, limit: usize) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    // Only the end is trimmed, so the line the model reads on from is right.
    let text = text.trim_end();
    if text.trim_start().is_empty() {
        return None;
    }
    let (shown, rest) = if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        // An oversized first line is only partially shown.
        let (end, line) = match text[..end].rfind('\n') {
            Some(i) => (i, text[..=i].lines().count() + 1),
            None => (end, 1),
        };
        (
            &text[..end],
            format!("\n\n[{label} goes on; read it with `read` from line {line} on.]"),
        )
    } else {
        (text, String::new())
    };
    Some(format!("<agents-md>\n{shown}\n</agents-md>{rest}"))
}

/// The local time as `YYYY-MM-DD HH:MM:SS +HH:MM`.
pub fn timestamp() -> Option<String> {
    let tm = local_time()?;
    let offset = tm.tm_gmtoff / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {sign}{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        offset.abs() / 60,
        offset.abs() % 60
    ))
}

fn local_time() -> Option<libc::tm> {
    let now = libc::time_t::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs(),
    )
    .ok()?;
    // SAFETY: `tm` is plain data, and `localtime_r` only writes into it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        Some(tm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_has_no_wall_clock_date() {
        // The date moves with the clock and would invalidate the cached system
        // prompt; each user message carries its own timestamp instead.
        let env = environment(&ToolRegistry::new());
        assert!(!env.contains("Today's date"), "{env}");
        assert!(!env.contains("date:"), "{env}");
    }

    #[test]
    fn timestamp_has_the_local_time_and_offset() {
        let stamp = timestamp().expect("local time");
        assert_eq!(stamp.len(), 26, "{stamp}");
        assert_eq!(&stamp[4..5], "-");
        assert_eq!(&stamp[10..11], " ");
        assert!(stamp[20..].starts_with('+') || stamp[20..].starts_with('-'));
    }
}
