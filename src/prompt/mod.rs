//! System prompts.
//!
//! The main agent's prompt is the template in `system.md`, with a section
//! describing the tools actually registered, one describing the environment
//! and the project's `AGENTS.md`. It is built once per conversation, so it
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

/// Tool definitions already carry usage, parameters and examples. Only
/// include guidance here that spans tools or depends on the session.
const CODE_MODE: &str = "For file discovery use `code` and its ALL_TOOLS list. Call read, grep or glob directly only \
    when offered separately. Filter large results in JavaScript.";

const CHROME: &str = "Chrome uses the user's signed-in profile. Use only tabs opened here or explicitly shared. \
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
    prompt + &user_notes() + &project_notes(&crate::tools::workdir::get())
}

/// Instructions for an agent type selected to talk directly to the user.
pub fn as_main(def: &AgentDef, tools: &ToolRegistry) -> String {
    format!("{}\n\n{}", def.instructions(), main_prompt(tools, def.name.contains(':')))
}

/// The prompt `/init` sends, including any additional user instructions.
pub fn init(args: &str) -> String {
    match args.trim() {
        "" => INIT.to_string(),
        args => format!("{INIT}\nAlso: {args}\n"),
    }
}

/// Use the child's filtered registry. The built-in explorer only searches
/// and skips user and project notes.
pub fn subagent(def: &AgentDef, tools: &ToolRegistry) -> String {
    let notes = if def.path.is_none() && def.name == "explore" {
        String::new()
    } else {
        user_notes() + &project_notes(&crate::tools::workdir::get())
    };
    format!(
        "{}\n\nOnly your final report goes back to the parent agent.\n\n{}# Environment\n\n{}{notes}",
        def.instructions(),
        tools_section(tools, def.name.contains(':')),
        environment(tools)
    )
}

fn tools_section(tools: &ToolRegistry, aliases: bool) -> String {
    let has = |name| tools.get(name).is_some();
    let mut lines = Vec::new();
    if has("code") {
        lines.push(CODE_MODE.to_owned());
    }
    if has("edit") || has("write") {
        lines.push("Attached @files count as read. A range or truncated file permits local edits only. \
                    Read the full current file before overwriting it.".to_owned());
    }
    if tools.names().any(crate::chrome::tools::is_tool) {
        lines.push(CHROME.to_owned());
    }
    let servers: BTreeSet<_> = tools.names()
        .filter_map(|name| name.strip_prefix("mcp__")?.split_once("__").map(|(server, _)| server))
        .collect();
    if !servers.is_empty() {
        let names = servers.into_iter().collect::<Vec<_>>().join(", ");
        lines.push(format!("Prefer matching MCP tools over shell workarounds. Connected servers: {names}."));
    }
    if aliases {
        let pairs: Vec<_> = crate::extensions::hooks::ALIASES.iter()
            .filter(|(name, _)| has(name))
            .map(|(name, aliases)| format!("{}={name}", aliases.join("/")))
            .collect();
        if !pairs.is_empty() {
            lines.push(format!("Claude Code aliases: {}. Skip TodoWrite and NotebookEdit.", pairs.join(", ")));
        }
    }
    if lines.is_empty() { String::new() } else { format!("# Tools\n\n- {}\n\n", lines.join("\n- ")) }
}

fn environment(tools: &ToolRegistry) -> String {
    let cwd = crate::tools::workdir::get();
    let git = cwd.ancestors().any(|dir| dir.join(".git").exists());
    let mut lines = vec![
        format!("- Working directory: {}", cwd.display()),
        format!("- Git repository: {}", if git { "yes" } else { "no" }),
        format!("- Platform: {} ({})", std::env::consts::OS, std::env::consts::ARCH),
    ];
    if tools.get("bash").is_some() {
        if let Ok(shell) = std::env::var("SHELL") && let Some(name) = Path::new(&shell).file_name() {
            lines.push(format!("- User's shell: {} (`bash` runs bash)", name.to_string_lossy()));
        }
        let commands = crate::tools::bash::added_commands();
        if !commands.is_empty() {
            let shown: Vec<String> = commands.iter().take(30).map(|c| format!("`{c}`")).collect();
            let more = if commands.len() > 30 { format!(" and {} more", commands.len() - 30) } else { String::new() };
            lines.push(format!("- Plugin commands on PATH: {}{more}", shown.join(", ")));
        }
    }
    if let Some(sandbox) = crate::security::sandbox::active() {
        lines.push(format!("- Sandbox: {}", sandbox.prompt_note()));
    }
    if let Some(date) = today() {
        lines.push(format!("- Today's date: {date}"));
    }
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
        command.args(["-c", "core.fsmonitor=false", "--no-pager"]).args(args).current_dir(dir);
        command.env("GIT_OPTIONAL_LOCKS", "0").stdin(std::process::Stdio::null()).kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(3), command.output()).await.ok()?.ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim_end().to_string())
    }
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    let (status, log, main) = tokio::join!(
        git(dir, &["status", "--short"]),
        git(dir, &["log", "--oneline", "-n", "5"]),
        git(dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]),
    );
    let status = status.unwrap_or_default();
    let lines: Vec<&str> = status.lines().collect();
    let mut shown = lines.iter().take(GIT_STATUS_LINES).copied().collect::<Vec<_>>().join("\n");
    if lines.len() > GIT_STATUS_LINES {
        shown.push_str(&format!("\n… and {} more (run `git status` to see them)", lines.len() - GIT_STATUS_LINES));
    }
    let mut text = format!(
        "{}\nThe git status when this conversation started; it does not change as the conversation goes on.\n\n\
         Current branch: {branch}\n",
        crate::agent::GIT_STATUS_START
    );
    if let Some(main) = main.as_deref().and_then(|m| m.strip_prefix("origin/")) {
        text.push_str(&format!("Main branch: {main}\n"));
    }
    text.push_str(&format!("\nStatus:\n{}\n", if shown.is_empty() { "(clean)" } else { &shown }));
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
    let Some(shown) = notes_text(&path, "`AGENTS.md`", NOTES_LIMIT) else { return String::new() };
    format!("\n\n# Project notes\n\nFollow `AGENTS.md` here unless it conflicts with user instructions.\n\n{shown}")
}

/// The section with `~/.harness/AGENTS.md`, the user's notes for every
/// project, empty without one.
fn user_notes() -> String {
    if crate::util::bare() {
        return String::new();
    }
    let Some(path) = crate::util::harness_home().map(|dir| dir.join("AGENTS.md")) else { return String::new() };
    let Some(shown) = notes_text(&path, &format!("`{}`", path.display()), OTHER_NOTES_LIMIT) else {
        return String::new();
    };
    format!("\n\n# User notes\n\n`~/.harness/AGENTS.md` applies across projects. User messages take precedence.\n\n{shown}")
}

/// The notes of the subdirectory holding `path`, an `AGENTS.md` that
/// `read` shows the model with the first file it reads below it; `label`
/// is how the result names it.
pub fn directory_notes(path: &Path, label: &str) -> Option<String> {
    if crate::util::bare() {
        return None;
    }
    let shown = notes_text(path, &format!("`{label}`"), OTHER_NOTES_LIMIT)?;
    let dir = Path::new(label).parent().map(|d| d.display().to_string()).unwrap_or_default();
    Some(format!("`{label}` applies under `{dir}/`. User instructions take precedence.\n\n{shown}"))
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
        (&text[..end], format!("\n\n[{label} goes on; read it with `read` from line {line} on.]"))
    } else {
        (text, String::new())
    };
    Some(format!("<agents-md>\n{shown}\n</agents-md>{rest}"))
}

/// The local date as `YYYY-MM-DD`.
fn today() -> Option<String> {
    let tm = local_time()?;
    Some(format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday))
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
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs(),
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
    use crate::tools::{FileTracker, GrepTool};

    #[test]
    fn fills_the_template() {
        let prompt = main(&ToolRegistry::with_defaults(FileTracker::default()));
        assert!(!prompt.contains("{{"), "{prompt}");
        assert!(prompt.contains("Attached @files"));
        assert!(!prompt.contains("Claude Code aliases") && !prompt.contains(CHROME));
        assert!(prompt.contains("- Working directory: "));
    }

    #[test]
    fn skips_tool_inventory_and_groups_mcp_servers() {
        let mut tools = ToolRegistry::new();
        tools.register(GrepTool);
        assert!(tools_section(&tools, false).is_empty());
        assert!(!main(&tools).contains("# Tools"));

        for name in ["mcp__fs__read_file", "mcp__fs__list", "mcp__github__search", "custom"] {
            tools.register(Named(name));
        }
        let section = tools_section(&tools, false);
        assert!(section.contains("Connected servers: fs, github."), "{section}");
        assert!(!section.contains("custom") && !section.contains("mcp__"), "{section}");

        crate::chrome::tools::register(&mut tools);
        let section = tools_section(&tools, false);
        assert_eq!(section.matches(CHROME).count(), 1);
        assert!(!section.contains("chrome_tabs"));
    }

    struct Named(&'static str);

    #[async_trait::async_trait]
    impl crate::tools::Tool for Named {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            ""
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn run(&self, _: serde_json::Value) -> crate::tools::ToolOutput {
            crate::tools::ToolOutput::ok("")
        }
    }

    #[test]
    fn explains_code_mode_only_when_the_tool_is_registered() {
        let mut tools = ToolRegistry::with_defaults(FileTracker::default());
        assert!(!main(&tools).contains(CODE_MODE));
        tools.register(Named("code"));
        let prompt = main(&tools);
        assert_eq!(prompt.matches(CODE_MODE).count(), 1);
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn maps_claude_code_tool_names() {
        let mut tools = ToolRegistry::with_defaults(FileTracker::default());
        tools.register(crate::extensions::skills::SkillTool::new(&[], crate::subagent::Forks::default()));
        let prompt = main(&tools);
        assert!(prompt.contains("Bash=bash") && prompt.contains("Glob/LS=glob"), "{prompt}");
        assert!(prompt.contains("Skill=skill") && !prompt.contains("Task=agent"), "only registered tools");
        assert!(prompt.contains("WebSearch=deepseek_search"), "{prompt}");
        assert!(prompt.contains("TodoWrite") && prompt.contains("NotebookEdit"));
    }

    #[test]
    fn plugin_agents_only_see_aliases_for_their_own_tools() {
        let mut tools = ToolRegistry::new();
        tools.register(GrepTool);
        let mut def = crate::subagent::explore();
        assert!(!subagent(&def, &tools).contains("Claude Code aliases"));
        def.name = "p:x".into();
        for prompt in [subagent(&def, &tools), as_main(&def, &tools)] {
            assert!(prompt.contains("Grep=grep"), "{prompt}");
            for absent in ["Task=agent", "Bash=bash", "Read=read", "wait_tasks", "User's shell"] {
                assert!(!prompt.contains(absent), "{prompt}");
            }
        }
    }

    #[test]
    fn carries_agents_md_when_present() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(project_notes(dir.path()), "");
        std::fs::write(dir.path().join("AGENTS.md"), " \n").unwrap();
        assert_eq!(project_notes(dir.path()), "", "a blank file adds nothing");
        std::fs::write(dir.path().join("AGENTS.md"), "# notes\n\nRun `make test`.\n").unwrap();
        let notes = project_notes(dir.path());
        assert!(notes.starts_with("\n\n# Project notes\n"), "{notes}");
        assert!(notes.contains("<agents-md>\n# notes\n\nRun `make test`.\n</agents-md>"), "{notes}");
        assert!(!notes.contains("goes on"), "{notes}");
    }

    #[test]
    fn cuts_a_long_agents_md_at_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let line = "é".repeat(99);
        let text: Vec<&str> = std::iter::repeat_n(line.as_str(), 300).collect();
        std::fs::write(dir.path().join("AGENTS.md"), text.join("\n")).unwrap();
        let notes = project_notes(dir.path());
        let shown = notes.split("<agents-md>\n").nth(1).unwrap().split("\n</agents-md>").next().unwrap();
        assert!(shown.len() <= NOTES_LIMIT && shown.ends_with(&line), "cut at a line");
        let lines = shown.lines().count();
        assert!(notes.ends_with(&format!("read it with `read` from line {} on.]", lines + 1)), "{notes}");
    }

    #[test]
    fn oversized_first_line_does_not_skip_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, "第一行\nsecond").unwrap();
        let notes = notes_text(&path, "AGENTS.md", 5).unwrap();
        assert!(notes.contains("\n第\n") && notes.ends_with("from line 1 on.]"), "{notes}");
    }

    #[test]
    fn init_adds_what_the_user_asked() {
        assert_eq!(init(" "), INIT);
        let prompt = init(" focus on the tests ");
        assert!(prompt.starts_with(INIT) && prompt.ends_with("\nAlso: focus on the tests\n"), "{prompt}");
    }

    #[tokio::test]
    async fn snapshots_the_git_repository() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(git_status(dir.path()).await, None, "not a repository");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).current_dir(dir.path()).output().unwrap().status.success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "trunk"]);
        std::fs::write(dir.path().join("a"), "a").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "first commit"]);
        let clean = git_status(dir.path()).await.unwrap();
        assert!(clean.starts_with("<git-status>") && clean.ends_with("</git-status>"), "{clean}");
        assert!(clean.contains("Current branch: trunk") && clean.contains("(clean)") && clean.contains("first commit"), "{clean}");
        for i in 0..45 {
            std::fs::write(dir.path().join(format!("n{i:02}")), "").unwrap();
        }
        let busy = git_status(dir.path()).await.unwrap();
        assert!(busy.contains("?? n00") && !busy.contains("?? n44") && busy.contains("… and 5 more"), "{busy}");
    }

    #[test]
    fn today_is_a_date() {
        let date = today().unwrap();
        assert_eq!(date.len(), 10, "{date}");
        assert!(date.starts_with("20"), "{date}");
    }

    #[test]
    fn timestamp_has_time_and_offset() {
        let stamp = timestamp().unwrap();
        assert_eq!(stamp.len(), 26, "{stamp}");
        assert!(stamp.starts_with("20"), "{stamp}");
        assert!(matches!(stamp.as_bytes()[20], b'+' | b'-'), "{stamp}");
    }
}
