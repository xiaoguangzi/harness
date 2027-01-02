use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::process::Command;

use std::path::Path;

use super::glob::expand_braces;
use super::{Tool, ToolOutput, parse_input, spill};
use crate::security::sandbox;

const TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_HEAD_LIMIT: usize = 120;
/// A script may ask for more lines than a direct call gets, but not without
/// bound: a broad `tools.grep` must not pull an entire repository into JS.
const SCRIPT_HEAD_LIMIT: usize = 500;
const MAX_HEAD_LIMIT: usize = 5_000;
const MAX_OUTPUT_BYTES: usize = 24_000;

/// Searches file contents by shelling out to ripgrep
/// (https://github.com/BurntSushi/ripgrep).
pub struct GrepTool;

#[derive(Deserialize, Default, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum OutputMode {
    Content,
    #[default]
    FilesWithMatches,
    Count,
}

impl OutputMode {
    /// What a `code` script gets for these output lines: the paths, each
    /// path's count, or the lines as text.
    fn value(self, lines: &[&str]) -> Value {
        match self {
            Self::FilesWithMatches => json!(lines),
            Self::Count => {
                let counts = lines
                    .iter()
                    .filter_map(|l| l.rsplit_once(':'))
                    .filter_map(|(path, n)| Some((path, n.parse::<u64>().ok()?)));
                Value::Object(
                    counts
                        .map(|(path, n)| (path.to_string(), json!(n)))
                        .collect(),
                )
            }
            Self::Content => json!(lines.join("\n")),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    output_mode: OutputMode,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default)]
    fixed_strings: bool,
    context: Option<u32>,
    head_limit: Option<usize>,
    /// 1-based output line to start from, for continuing a truncated search.
    offset: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    /// PCRE2, the default: Perl-compatible syntax.
    Pcre,
    /// ripgrep's own engine, when the build lacks PCRE2.
    Default,
    /// Literal strings.
    Fixed,
}

impl Input {
    fn rg_args(&self, engine: Engine) -> Vec<String> {
        let mut args: Vec<String> = [
            "--with-filename",
            "--no-config", // the user's rg config cannot change the tool's semantics
            "--no-require-git", // honour .gitignore outside a repository too
            "--color=never",
            "--sort=path", // stable output order for paging
        ]
        .map(String::from)
        .to_vec();
        match engine {
            Engine::Fixed => args.push("--fixed-strings".into()),
            Engine::Pcre => args.push("--pcre2".into()),
            Engine::Default => {}
        }
        match self.output_mode {
            OutputMode::Content => {
                args.push("--line-number".into());
                if !spill::for_script() {
                    // Locate the match even in minified files with ':' in the path.
                    args.extend(["--null".into(), "--column".into()]);
                }
                if let Some(n) = self.context {
                    args.push(format!("--context={n}"));
                }
            }
            OutputMode::FilesWithMatches => args.push("--files-with-matches".into()),
            OutputMode::Count => args.push("--count".into()),
        }
        if self.case_insensitive {
            args.push("--ignore-case".into());
        }
        for glob in self.glob.iter().flat_map(|g| expand_braces(g)) {
            for glob in anchored_globs(&glob, self.path.as_deref()) {
                args.push(format!("--glob={glob}"));
            }
        }
        args.push("-e".into());
        args.push(self.pattern.clone());
        args.push("--".into());
        args.push(self.path.clone().unwrap_or_else(|| ".".into()));
        args
    }
}

/// `pattern` as `--glob` arguments that match relative to the search `path`,
/// not to the path as ripgrep prints it (which starts with `path`). A pattern
/// without `/` matches a file name at any depth either way.
pub(super) fn anchored_globs(pattern: &str, path: Option<&str>) -> Vec<String> {
    if !pattern.contains('/') || pattern.starts_with("**/") {
        return vec![pattern.to_string()];
    }
    let root = path
        .map(|p| p.trim_end_matches('/'))
        .filter(|p| !p.is_empty() && *p != ".");
    match root {
        Some(root) if Path::new(root).is_absolute() => {
            // ripgrep matches the path it prints, which starts with the
            // absolute root without its leading `/`: anchor at that path.
            vec![format!(
                "**/{}/{}",
                root.trim_start_matches('/'),
                pattern.trim_start_matches('/')
            )]
        }
        Some(root) => vec![format!(
            "{}/{}",
            super::glob::escape(root),
            pattern.trim_start_matches('/')
        )],
        None => vec![pattern.to_string()],
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn returns(&self) -> &str {
        "string[] /* paths, by default */ | {[path: string]: number} /* count */ | string /* content */"
    }

    fn description(&self) -> &str {
        "Search file contents with a Perl-compatible regular expression (powered by ripgrep). \
         Searches recursively, honours .gitignore and skips binary files. \
         `output_mode` is `files_with_matches` (default: matching file paths), `content` \
         (matching lines as path:line:text, with optional `context` lines) or `count` \
         (matches per file). Output is limited to `head_limit` lines (default 120; 500 inside \
         code scripts; at most 5000), starting at 1-based `offset`. When it is truncated, pass \
         the `offset` the footer gives to see the next lines. Use it for content search, not \
         for finding files by name (use `glob`). Direct content results preview long lines near the first match. Prefer this over running grep through `bash`."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Perl-compatible regular expression to search for."
                },
                "path": {
                    "type": "string",
                    "description": "File or directory to search (default: working directory)."
                },
                "glob": {
                    "type": "string",
                    "description": "Only search files matching this glob, e.g. `*.rs` or `src/**/*.{ts,tsx}`."
                },
                "output_mode": {
                    "type": "string",
                    "enum": ["files_with_matches", "content", "count"],
                    "description": "What to return (default files_with_matches)."
                },
                "case_insensitive": {
                    "type": "boolean",
                    "description": "Match case-insensitively (default false)."
                },
                "fixed_strings": {
                    "type": "boolean",
                    "description": "Treat pattern as a literal string instead of a regex (default false)."
                },
                "context": {
                    "type": "integer",
                    "description": "Lines of context around each match; content mode only."
                },
                "head_limit": {
                    "type": "integer",
                    "description": "Maximum number of output lines (default 120, at most 5000; 500 in code scripts)."
                },
                "offset": {
                    "type": "integer",
                    "description": "1-based output line to start from (default 1). Use the offset a truncated result names to continue."
                }
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    fn on_steer(&self) -> crate::runtime::OnSteer {
        crate::runtime::OnSteer::Cancel
    }

    fn read_only(&self) -> bool {
        true
    }

    fn normalize_input(&self, input: &mut Map<String, Value>) {
        super::rename(input, "-i", "case_insensitive");
        super::rename(input, "-F", "fixed_strings");
        super::rename(input, "-C", "context");
        // `context` lines go before and after each match, so they also do
        // for Claude Code's `-B` (before) and `-A` (after): the most asked.
        let lines = |v: &Value| v.as_u64().or_else(|| v.as_str()?.parse().ok());
        for key in ["-A", "-B"] {
            let Some(n) = input.remove(key) else { continue };
            if input.get("context").is_none_or(|c| lines(c) < lines(&n)) {
                input.insert("context".into(), n);
            }
        }
        // Content always comes with line numbers.
        input.remove("-n");
    }

    async fn run_admitted(&self, input: Value, _guard: super::scheduling::Guard) -> ToolOutput {
        if let Err(reason) = super::snapshot::wait_admitted().await {
            return ToolOutput::error(reason);
        }
        self.run(input).await
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let mut input: Input = parse_input!(input);
        if super::workdir::current().is_some() {
            input.path = Some(super::workdir::resolve(
                input.path.as_deref().unwrap_or("."),
            ));
        }

        let mut retried_fixed = false;
        let engine = if input.fixed_strings {
            Engine::Fixed
        } else {
            Engine::Pcre
        };
        let stdout = match rg(input.rg_args(engine)).await {
            Ok(Some(stdout)) => stdout,
            Ok(None) => {
                return ToolOutput::ok("No matches found").with_value(input.output_mode.value(&[]));
            }
            // A ripgrep built without PCRE2: use its own engine instead.
            Err(e) if engine == Engine::Pcre && !pcre2_available(&e.content) => {
                match rg(input.rg_args(Engine::Default)).await {
                    Ok(Some(stdout)) => stdout,
                    Ok(None) => {
                        return ToolOutput::ok("No matches found")
                            .with_value(input.output_mode.value(&[]));
                    }
                    Err(err) => return err,
                }
            }
            Err(e) if engine == Engine::Pcre && invalid_regex(&e.content) => {
                retried_fixed = true;
                match rg(input.rg_args(Engine::Fixed)).await {
                    Ok(Some(stdout)) => stdout,
                    Ok(None) => {
                        return ToolOutput::ok(
                            "No matches found (pattern was not a valid regex, retried as literal string; escape special characters like `(`, `[` for regex)",
                        )
                        .with_value(input.output_mode.value(&[]));
                    }
                    Err(err) => return err,
                }
            }
            Err(e) => return e,
        };
        let stdout = strip_current(&stdout);
        // A script gets more lines by default, but still a bounded amount.
        let limit = match (input.head_limit, spill::for_script()) {
            (Some(n), _) => n.clamp(1, MAX_HEAD_LIMIT),
            (None, true) => SCRIPT_HEAD_LIMIT,
            (None, false) => DEFAULT_HEAD_LIMIT,
        };
        let total = stdout.lines().count();
        let offset = input.offset.unwrap_or(1).max(1);
        if offset > total && total > 0 {
            return ToolOutput::error(format!("offset {offset} is past the end ({total} lines)"));
        }
        let lines: Vec<&str> = stdout.lines().skip(offset - 1).take(limit).collect();
        let previews;
        let lines = if !spill::for_script() && input.output_mode == OutputMode::Content {
            previews = lines
                .iter()
                .map(|line| preview_line(line))
                .collect::<Vec<_>>();
            previews.iter().map(String::as_str).collect()
        } else {
            lines
        };
        let mut text = lines.join("\n");
        let last = offset.saturating_sub(1) + lines.len();
        // A script gets the lines alone, and may count them.
        let mut notes = None;
        if total > last && spill::for_script() {
            notes = Some(format!(
                "\n[grep `{}` gave the script lines {offset}-{last} of {total}: raise head_limit or narrow the search for the rest]",
                input.pattern
            ));
        } else if total > last {
            text.push_str(&format!(
                "\n... [showing lines {offset}-{last} of {total}; pass offset={} to continue, raise head_limit, or narrow the search]",
                last + 1
            ));
        }
        if retried_fixed {
            text.push_str("\n[pattern was not a valid regex; matched as a literal string]");
        }
        ToolOutput {
            notes,
            ..ToolOutput::ok(spill::shorten(&text, MAX_OUTPUT_BYTES, "grep"))
                .with_value(input.output_mode.value(&lines))
        }
    }
}

/// Direct content searches use rg's byte column. Preserve the normal
/// path:line:text and path-line-text formats, including context separators.
fn preview_line(line: &str) -> String {
    const WIDTH: usize = 2000;
    let Some((path, rest)) = line.split_once('\0') else {
        return line.to_owned();
    };
    let (prefix, body, position) = match rest.split_once([':', '-']) {
        Some((number, tail)) if rest.as_bytes()[number.len()] == b':' => {
            let Some((col, body)) = tail.split_once(':') else {
                return format!("{path}:{rest}");
            };
            let position = col.parse::<usize>().unwrap_or(1).saturating_sub(1);
            (format!("{path}:{number}:"), body, position)
        }
        Some((number, body)) => (format!("{path}-{number}-"), body, 0),
        None => return format!("{path}:{rest}"),
    };
    if body.len() <= WIDTH {
        return format!("{prefix}{body}");
    }
    let start =
        body.floor_char_boundary(position.saturating_sub(WIDTH / 2).min(body.len() - WIDTH));
    let end = body.floor_char_boundary(start + WIDTH);
    let left = if start > 0 { "…" } else { "" };
    let right = if end < body.len() { "…" } else { "" };
    format!(
        "{prefix}{left}{}{right} [preview of {} bytes]",
        &body[start..end],
        body.len()
    )
}

/// Where `rg` is looked for after the login shell's `PATH`: the usual
/// per-user prefixes, for when the snapshot is off or failed and the harness
/// was started without them (the desktop app, for one).
const FALLBACK_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

fn rg_program() -> Option<PathBuf> {
    let path = super::snapshot::path();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    dirs.extend(FALLBACK_DIRS.iter().map(PathBuf::from));
    find_program_in(&dirs, "rg")
}

fn find_program_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.iter().map(|dir| dir.join(name)).find(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

const NOT_INSTALLED: &str = "rg (ripgrep) is not installed. Install it (e.g. `apt install ripgrep` or \
     `brew install ripgrep`) to enable the grep and glob tools.";

/// Whether ripgrep was built without PCRE2 (its `--pcre2` then fails before
/// looking at any pattern).
fn pcre2_available(error: &str) -> bool {
    !error.contains("PCRE2 is not available") && !error.contains("pcre2 feature")
}

/// Whether ripgrep's error is about the pattern itself (so retrying it as a
/// literal string may still find something).
fn invalid_regex(error: &str) -> bool {
    [
        "PCRE2: error compiling pattern",
        "regex parse error",
        "error parsing pattern",
        "error compiling pattern",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

/// Ripgrep prints paths as given, so the default `.` path prefixes every hit
/// with `./`; drop it to keep `path:line:text` as before.
pub(super) fn strip_current(output: &str) -> String {
    output
        .lines()
        .map(|line| line.strip_prefix("./").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs ripgrep with `args`, in the sandbox when it is on: what it printed,
/// `None` if it found nothing, or the error for the model.
pub(super) async fn rg(args: Vec<String>) -> Result<Option<String>, ToolOutput> {
    let Some(program) = rg_program() else {
        return Err(ToolOutput::error(NOT_INSTALLED));
    };
    let program = program.to_string_lossy().into_owned();
    let command = match sandbox::active() {
        Some(sandbox) => sandbox
            .command(&program, args)
            .map(|(c, guard)| (c, Some(guard))),
        None => {
            let mut command = Command::new(&program);
            command.args(args);
            Ok((command, None))
        }
    };
    let spawned = command.and_then(|(mut command, guard)| {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        Ok((child, guard))
    });
    let (child, _sandboxed) = match spawned {
        Ok(spawned) => spawned,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolOutput::error(NOT_INSTALLED));
        }
        Err(e) => return Err(ToolOutput::error(format!("Failed to run rg: {e}"))),
    };
    let output = match tokio::time::timeout(TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(ToolOutput::error(format!("Failed to run rg: {e}"))),
        Err(_) => {
            return Err(ToolOutput::error(
                "Search timed out; narrow `path` or `glob`",
            ));
        }
    };

    // ripgrep exits 0 on matches, 1 on no matches, 2 on errors. Files it
    // cannot read (such as those the sandbox hides) still leave results on
    // stdout with a non-zero status, which are kept.
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    match output.status.code() {
        Some(0) => Ok(Some(stdout)),
        Some(1) => Ok(None),
        Some(2) if !stdout.is_empty() => Ok(Some(stdout)),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = stderr.trim();
            Err(ToolOutput::error(if message.is_empty() {
                "rg failed".into()
            } else {
                format!("rg failed: {message}")
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn only_direct_content_previews_long_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bundle.js");
        let body = format!("{}NEEDLE{}", "界".repeat(100_000), "x".repeat(9000));
        std::fs::write(&path, format!("before\n{body}\nafter")).unwrap();
        let input = json!({"path":path,"pattern":"NEEDLE","output_mode":"content","context":1});
        let direct = GrepTool.run(input.clone()).await;
        assert!(direct.content.contains("NEEDLE"), "{}", direct.content);
        assert!(direct.content.contains("-1-before"));
        assert!(direct.content.contains(":2:…"));
        assert!(direct.content.contains("-3-after"));
        assert!(direct.content.len() < 4096);
        let script = spill::whole(GrepTool.run(input)).await;
        assert!(script.content.contains(&body));
        assert!(script.value.unwrap().as_str().unwrap().contains(&body));
    }

    #[tokio::test]
    async fn offset_continues_a_truncated_search() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..6 {
            std::fs::write(
                dir.path().join(format!("f{i}.txt")),
                format!("needle {i}\nother\n"),
            )
            .unwrap();
        }
        let tool = GrepTool;
        let root = dir.path().to_string_lossy().to_string();
        let first = tool
            .run(json!({
                "pattern": "needle",
                "path": root,
                "output_mode": "content",
                "head_limit": 3
            }))
            .await;
        assert!(!first.is_error, "{}", first.content);
        assert!(
            first.content.contains("showing lines 1-3 of 6")
                && first.content.contains("pass offset=4"),
            "{}",
            first.content
        );
        let next = tool
            .run(json!({
                "pattern": "needle",
                "path": root,
                "output_mode": "content",
                "head_limit": 3,
                "offset": 4
            }))
            .await;
        assert!(!next.is_error, "{}", next.content);
        assert!(
            next.content.contains("showing lines 4-6 of 6")
                || !next.content.contains("showing lines"),
            "{}",
            next.content
        );
        // Every match was shown exactly once across the two pages.
        let mut all: Vec<&str> = first
            .content
            .lines()
            .chain(next.content.lines())
            .filter(|l| l.contains(":1:needle"))
            .collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 6, "{all:?}");
        // An offset past the end is an error that names the total.
        let past = tool
            .run(json!({
                "pattern": "needle",
                "path": root,
                "output_mode": "content",
                "offset": 99
            }))
            .await;
        assert!(past.is_error, "{}", past.content);
        assert!(
            past.content.contains("past the end (6 lines)"),
            "{}",
            past.content
        );
    }

    #[test]
    fn schema_documents_offset() {
        let schema = GrepTool.input_schema();
        assert_eq!(schema["properties"]["offset"]["type"], json!("integer"));
        assert!(schema["additionalProperties"] == false);
    }

    #[test]
    fn finds_rg_beyond_the_inherited_path() {
        // The desktop app inherits a bare `/usr/bin:/bin` PATH; rg lives in a
        // per-user prefix (Homebrew, `/usr/local/bin`), so it is still found.
        let dirs: Vec<std::path::PathBuf> =
            ["/usr/bin", "/bin", "/opt/homebrew/bin", "/usr/local/bin"]
                .map(std::path::PathBuf::from)
                .to_vec();
        if let Some(found) = find_program_in(&dirs, "rg") {
            assert!(found.is_absolute());
        }
    }

    #[test]
    fn globs_are_anchored_to_the_search_path() {
        assert_eq!(anchored_globs("*.rs", Some("src")), vec!["*.rs"]);
        assert_eq!(
            anchored_globs("deep/*.rs", Some("src")),
            vec!["src/deep/*.rs"]
        );
        assert_eq!(anchored_globs("src/**/*.rs", None), vec!["src/**/*.rs"]);
        assert_eq!(
            anchored_globs("src/*.rs", Some("/tmp/repo")),
            vec!["**/tmp/repo/src/*.rs"]
        );
    }

    #[test]
    fn strip_current_drops_leading_dot_slash() {
        assert_eq!(strip_current("./a.rs\n./b/c.rs"), "a.rs\nb/c.rs");
        assert_eq!(strip_current("/abs/a.rs\n./x:1:y"), "/abs/a.rs\nx:1:y");
    }

    #[tokio::test]
    async fn rg_finds_and_pages_results() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "needle\n").unwrap();
        std::fs::write(dir.path().join("b.rs"), "nothing\n").unwrap();
        std::fs::write(dir.path().join("ignore.txt"), "needle\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "ignore.txt\n").unwrap();
        let tool = GrepTool;
        let root = dir.path().to_string_lossy().to_string();
        let found = tool
            .run(json!({"pattern": "needle", "path": root, "glob": "*.rs"}))
            .await;
        assert!(!found.is_error, "{}", found.content);
        assert!(found.content.contains("a.rs"), "{}", found.content);
        assert!(!found.content.contains("b.rs"), "{}", found.content);
        let content = tool
            .run(json!({
                "pattern": "needle",
                "path": root,
                "output_mode": "content",
                "case_insensitive": true
            }))
            .await;
        assert!(!content.is_error, "{}", content.content);
        assert!(
            content.content.contains("a.rs:1:needle"),
            "{}",
            content.content
        );
        // .gitignore is honoured outside a git repository too.
        assert!(
            !content.content.contains("ignore.txt"),
            "{}",
            content.content
        );
        let counts = tool
            .run(json!({"pattern": "needle", "path": root, "output_mode": "count"}))
            .await;
        assert!(!counts.is_error, "{}", counts.content);
        let counts = counts.value.unwrap();
        let object = counts.as_object().unwrap();
        let a = object
            .iter()
            .find(|(key, _)| key.ends_with("a.rs"))
            .map(|(_, n)| n.clone());
        assert_eq!(a, Some(json!(1)), "{counts}");
        assert!(!object.keys().any(|key| key.ends_with("b.rs")), "{counts}");
    }

    #[tokio::test]
    async fn invalid_regex_retries_as_literal() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "const [changing, set]\n").unwrap();
        let tool = GrepTool;
        let out = tool
            .run(json!({
                "pattern": "const [changing",
                "path": dir.path().to_string_lossy(),
                "output_mode": "content"
            }))
            .await;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("a.txt:1:"), "{}", out.content);
        assert!(
            out.content.contains("was not a valid regex"),
            "{}",
            out.content
        );
    }
}
