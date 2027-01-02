use std::path::Path;
use std::time::SystemTime;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::grep::anchored_globs;
use super::{Tool, ToolOutput, parse_input, spill};

/// Paths listed unless `head_limit` says otherwise, and the most it may say.
const DEFAULT_HEAD_LIMIT: usize = 100;
const MAX_HEAD_LIMIT: usize = 1_000;
const MAX_OUTPUT_BYTES: usize = 24_000;
/// The most patterns one brace pattern expands into.
const MAX_EXPANSIONS: usize = 64;
/// Finds files by name with a glob pattern, through ripgrep like `grep`, so
/// it honours .gitignore and the sandbox the same way.
pub struct GlobTool;

#[derive(Deserialize, Default, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Sort {
    /// Most recently modified first (the default).
    #[default]
    Mtime,
    /// Ascending path order, so paging through a large result is stable.
    Path,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: Option<String>,
    head_limit: Option<usize>,
    #[serde(default)]
    sort: Sort,
}

impl Input {
    fn rg_args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "--files",
            "--no-config", // the user's rg config cannot change the tool's semantics
            "--no-require-git", // honour .gitignore outside a repository too
            "--no-messages",
            "--color=never",
        ]
        .map(String::from)
        .to_vec();
        for pattern in expand_braces(&self.pattern) {
            for pattern in anchored_globs(&pattern, self.path.as_deref()) {
                args.push(format!("--glob={pattern}"));
            }
        }
        args.push("--".into());
        args.push(self.path.clone().unwrap_or_else(|| ".".into()));
        args
    }
}

/// `src/*.{ts,tsx}` as `src/*.ts` and `src/*.tsx`, one pattern for each
/// alternative.
pub(super) fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_string()];
    };
    let mut depth = 0;
    let mut parts = Vec::new();
    let mut start = open + 1;
    for (i, c) in pattern[open..].char_indices().map(|(i, c)| (i + open, c)) {
        match c {
            '{' => depth += 1,
            '}' if depth == 1 => {
                parts.push(&pattern[start..i]);
                let (head, tail) = (&pattern[..open], &pattern[i + 1..]);
                if parts.len() == 1 {
                    // `{x}` is no alternative; keep it as written.
                    return expand_braces(tail)
                        .into_iter()
                        .map(|t| format!("{head}{{{}}}{t}", parts[0]))
                        .collect();
                }
                let mut out = Vec::new();
                for part in parts {
                    for rest in expand_braces(&format!("{part}{tail}")) {
                        if out.len() < MAX_EXPANSIONS {
                            out.push(format!("{head}{rest}"));
                        }
                    }
                }
                return out;
            }
            '}' => depth -= 1,
            ',' if depth == 1 => {
                parts.push(&pattern[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    vec![pattern.to_string()]
}

/// `path` with the characters globs give a meaning escaped.
pub(super) fn escape(path: &str) -> String {
    path.chars().fold(String::new(), |mut out, c| {
        if "*?[]{}\\!".contains(c) {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn returns(&self) -> &str {
        "string[]"
    }

    fn description(&self) -> &str {
        "Find files by name with a glob pattern, such as `**/*.rs` or `src/**/*.{ts,tsx}`. Searches \
         recursively, honours .gitignore and skips hidden files; returns paths, the most recently \
         modified first by default (or path order with `sort: \"path\"`), at most `head_limit` \
         (default 100; 1000 in code scripts). A pattern without `/` matches file names at any depth \
         (`*.rs`); one with `/` matches paths relative to `path`. When the output is truncated, \
         narrow the pattern or path, raise `head_limit`, or page on with `sort: \"path\"` and a \
         narrower pattern. Use it to find files by name, and `grep` to find them by content."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob to match, e.g. `**/*.rs`, `src/**/test_*.py` or `*.{json,toml}`."
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search (default: working directory)."
                },
                "head_limit": {
                    "type": "integer",
                    "description": "List at most this many paths (default 100, at most 1000; 1000 in code scripts)."
                },
                "sort": {
                    "type": "string",
                    "enum": ["mtime", "path"],
                    "description": "Order: `mtime` most recently modified first (default), or `path` ascending path order for stable paging."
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
        let stdout = match super::grep::rg(input.rg_args()).await {
            Ok(Some(stdout)) => super::grep::strip_current(&stdout),
            Ok(None) => return ToolOutput::ok("No files found").with_value(json!([])),
            Err(e) => return e,
        };
        // A script gets up to the direct maximum unless it asks for fewer.
        let limit = match (input.head_limit, spill::for_script()) {
            (Some(n), _) => n.clamp(1, MAX_HEAD_LIMIT),
            (None, true) => MAX_HEAD_LIMIT,
            (None, false) => DEFAULT_HEAD_LIMIT,
        };
        let sort = input.sort;
        let Ok((paths, total)) = tokio::task::spawn_blocking(move || {
            let mut seen = std::collections::HashSet::new();
            let mut files: Vec<(SystemTime, String)> = stdout
                .lines()
                .filter(|p| !p.is_empty() && seen.insert(*p))
                .map(|p| {
                    let mtime = Path::new(p)
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    (mtime, p.to_string())
                })
                .collect();
            match sort {
                Sort::Mtime => files.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1))),
                Sort::Path => files.sort_by(|a, b| a.1.cmp(&b.1)),
            }
            let total = files.len();
            let paths: Vec<String> = files.into_iter().take(limit).map(|(_, p)| p).collect();
            (paths, total)
        })
        .await
        else {
            return ToolOutput::error("glob sorting task was cancelled");
        };
        let mut text = paths.join("\n");
        let mut notes = None;
        if total > limit && spill::for_script() {
            notes = Some(format!(
                "\n[glob `{}` gave the script {limit} of {total} paths: raise head_limit or narrow the pattern for the rest]",
                input.pattern
            ));
        } else if total > limit {
            let order = match sort {
                Sort::Mtime => "most recently modified",
                Sort::Path => "first in path order",
            };
            let hint = match sort {
                Sort::Mtime => {
                    "sort=\"path\" for stable path order, narrow the pattern or path, or raise head_limit"
                }
                Sort::Path => "narrow the pattern or path, or raise head_limit",
            };
            text.push_str(&format!(
                "\n... [showing the {limit} {order} of {total} files; {hint}]"
            ));
        }
        ToolOutput {
            notes,
            ..ToolOutput::ok(spill::shorten(&text, MAX_OUTPUT_BYTES, "glob"))
                .with_value(json!(paths))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn glob_finds_files_including_empty_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "x\n").unwrap();
        std::fs::write(dir.path().join("b.rs"), "").unwrap();
        std::fs::write(dir.path().join("note.txt"), "x\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "note.txt\n").unwrap();
        let tool = GlobTool;
        let out = tool
            .run(json!({"pattern": "*.rs", "path": dir.path().to_string_lossy()}))
            .await;
        assert!(!out.is_error, "{}", out.content);
        let names: Vec<String> = out
            .value
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                std::path::Path::new(v.as_str().unwrap())
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&"a.rs".to_string()) && names.contains(&"b.rs".to_string()));
    }

    #[tokio::test]
    async fn sort_path_orders_stably_and_footer_hints_continuation() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["c.rs", "a.rs", "b.rs"] {
            std::fs::write(dir.path().join(name), "x\n").unwrap();
        }
        let tool = GlobTool;
        let root = dir.path().to_string_lossy().to_string();
        let by_path = tool
            .run(json!({"pattern": "*.rs", "path": root, "sort": "path", "head_limit": 2}))
            .await;
        assert!(!by_path.is_error, "{}", by_path.content);
        let value = by_path.value.as_deref().unwrap();
        let names: Vec<String> = value
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                std::path::Path::new(v.as_str().unwrap())
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        assert_eq!(names, vec!["a.rs", "b.rs"]);
        // It names the count and how to continue.
        assert!(
            by_path.content.contains("of 3 files"),
            "{}",
            by_path.content
        );
        assert!(
            by_path.content.contains("raise head_limit") || by_path.content.contains("narrow"),
            "{}",
            by_path.content
        );

        // Default order (mtime) hints at the stable path order too.
        let by_mtime = tool
            .run(json!({"pattern": "*.rs", "path": root, "head_limit": 2}))
            .await;
        assert!(!by_mtime.is_error, "{}", by_mtime.content);
        assert!(
            by_mtime.content.contains("most recently modified"),
            "{}",
            by_mtime.content
        );
        assert!(
            by_mtime.content.contains("sort=\"path\""),
            "{}",
            by_mtime.content
        );

        // Without truncation no footer appears, in either order.
        let all = tool
            .run(json!({"pattern": "*.rs", "path": root, "sort": "path"}))
            .await;
        assert!(!all.is_error, "{}", all.content);
        assert!(!all.content.contains("showing the"), "{}", all.content);
    }

    #[test]
    fn schema_documents_sort() {
        let schema = GlobTool.input_schema();
        assert_eq!(
            schema["properties"]["sort"]["enum"],
            json!(["mtime", "path"])
        );
        assert!(schema["additionalProperties"] == false);
    }
}
