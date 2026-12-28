use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::process::Command;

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

/// Searches file contents by shelling out to ugrep
/// (https://github.com/Genivia/ugrep).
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

impl Input {
    fn ugrep_args(&self, fixed: bool) -> Vec<String> {
        let mut args: Vec<String> = [
            "--recursive",
            "--with-filename",
            "--ignore-files", // honour .gitignore
            "--ignore-binary",
            "--no-messages", // skip unreadable files silently
            "--color=never",
            "--sort", // stable output order
        ]
        .map(String::from)
        .to_vec();
        if fixed || self.fixed_strings {
            args.push("--fixed-strings".into());
        } else {
            args.push("--perl-regexp".into());
        }
        match self.output_mode {
            OutputMode::Content => {
                args.push("--line-number".into());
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
        // ugrep's globs have no `{a,b}`: one `--glob` for each alternative.
        for glob in self.glob.iter().flat_map(|g| expand_braces(g)) {
            args.push(format!("--glob={glob}"));
        }
        args.push("-e".into());
        args.push(self.pattern.clone());
        args.push("--".into());
        args.push(self.path.clone().unwrap_or_else(|| ".".into()));
        args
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
        "Search file contents with a Perl-compatible regular expression (powered by ugrep). \
         Searches recursively, honours .gitignore and skips binary files. \
         `output_mode` is `files_with_matches` (default: matching file paths), `content` \
         (matching lines as path:line:text, with optional `context` lines) or `count` \
         (matches per file). Output is limited to `head_limit` lines (default 120; 500 inside \
         code scripts; at most 5000), starting at 1-based `offset`. When it is truncated, pass \
         the `offset` the footer gives to see the next lines. Use it for content search, not \
         for finding files by name (use `glob`). Prefer this over running grep through `bash`."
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

    async fn run(&self, input: Value) -> ToolOutput {
        let mut input: Input = parse_input!(input);
        if super::workdir::current().is_some() {
            input.path = Some(super::workdir::resolve(
                input.path.as_deref().unwrap_or("."),
            ));
        }

        let mut retried_fixed = false;
        let stdout = match ugrep(input.ugrep_args(false)).await {
            Ok(Some(stdout)) => stdout,
            Ok(None) => {
                return ToolOutput::ok("No matches found").with_value(input.output_mode.value(&[]));
            }
            Err(e) if !input.fixed_strings && e.content.contains("error at position") => {
                retried_fixed = true;
                match ugrep(input.ugrep_args(true)).await {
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

/// Runs ugrep with `args`, in the sandbox when it is on: what it printed,
/// `None` if it found nothing, or the error for the model.
pub(super) async fn ugrep(args: Vec<String>) -> Result<Option<String>, ToolOutput> {
    let command = match sandbox::active() {
        Some(sandbox) => sandbox
            .command("ugrep", args)
            .map(|(c, guard)| (c, Some(guard))),
        None => {
            let mut command = Command::new("ugrep");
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
            return Err(ToolOutput::error(
                "ugrep is not installed. Install it (e.g. `apt install ugrep` or \
                 `brew install ugrep`) to enable the grep and glob tools.",
            ));
        }
        Err(e) => return Err(ToolOutput::error(format!("Failed to run ugrep: {e}"))),
    };
    let output = match tokio::time::timeout(TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(ToolOutput::error(format!("Failed to run ugrep: {e}"))),
        Err(_) => {
            return Err(ToolOutput::error(
                "Search timed out; narrow `path` or `glob`",
            ));
        }
    };

    // ugrep exits 0 on matches, 1 on no matches, 2 on errors. Files it
    // cannot read (such as those the sandbox hides) are skipped quietly
    // but still make it exit 2.
    let quiet = output.stderr.is_empty();
    match output.status.code() {
        Some(0) => {}
        Some(2) if quiet && !output.stdout.is_empty() => {}
        Some(1) => return Ok(None),
        Some(2) if quiet => return Ok(None),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ToolOutput::error(format!(
                "ugrep failed: {}",
                stderr.trim()
            )));
        }
    }
    Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
}
