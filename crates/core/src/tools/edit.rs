use std::path::Path;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{FileChange, FileTracker, Tool, ToolOutput, parse_input};

/// Replaces an exact piece of a file, so a change costs as much as the
/// change rather than the whole file.
pub struct EditTool {
    files: FileTracker,
    documents: Option<std::sync::Arc<harness_workspace::documents::DocumentStore>>,
}

impl EditTool {
    pub fn new(files: FileTracker) -> Self {
        Self {
            files,
            documents: None,
        }
    }

    pub fn new_with_documents(
        files: FileTracker,
        documents: std::sync::Arc<harness_workspace::documents::DocumentStore>,
    ) -> Self {
        Self {
            files,
            documents: Some(documents),
        }
    }

    fn directory_notes(&self, path: &Path) -> String {
        let root = super::workdir::get();
        let mut text = String::new();
        for note in self.files.new_notes(&root, path) {
            let label = note
                .strip_prefix(&root)
                .unwrap_or(&note)
                .display()
                .to_string();
            if let Some(notes) = crate::prompt::directory_notes(&note, &label) {
                text.push_str("\n\n");
                text.push_str(&notes);
            }
        }
        text
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for EditTool {
    fn access(&self, input: &Value) -> super::scheduling::Access {
        super::scheduling::file_access(input)
    }

    fn normalize_input(&self, input: &mut Map<String, Value>) {
        super::rename(input, "file_path", "path");
    }

    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Change part of an existing file by replacing `old_string` with `new_string`. \
         `old_string` must match the file exactly, whitespace and indentation included, without \
         the line-number prefix `read` shows, and must occur once unless `replace_all` is set. \
         Keep enough context for uniqueness. Batch related edits in one response. \
         An exact non-whitespace snippet from search usually suffices without a prior read: it is \
         verified against the current file unless `read` is unavailable or a `read` permission \
         rule or hook applies. Read the affected lines first for a whitespace-only match, or when \
         the edit reports the file is unread or changed. No reread after your edits. \
         Edits to one file in the same response \
         apply in order. Relative paths resolve against the working directory."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path of the file to change."
                },
                "old_string": {
                    "type": "string",
                    "description": "The exact text to replace."
                },
                "new_string": {
                    "type": "string",
                    "description": "The text to put in its place; empty to delete it."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace every occurrence instead of requiring exactly one. Defaults to false."
                }
            },
            "required": ["path", "old_string", "new_string"],
            "additionalProperties": false
        })
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let mut input: Input = parse_input!(input);
        input.path = super::workdir::resolve(&input.path);
        if let Err(e) = crate::subagent::worktree::check_write(Path::new(&input.path)) {
            return ToolOutput::error(e);
        }
        if let Some(documents) = &self.documents
            && let Err(e) = documents.check_direct_write(Path::new(&input.path))
        {
            return ToolOutput::error(e);
        }
        if input.old_string.is_empty() {
            return ToolOutput::error("`old_string` is empty; to create a file, use `write`");
        }
        if input.old_string == input.new_string {
            return ToolOutput::error(
                "`old_string` and `new_string` are the same; nothing to change",
            );
        }
        let path = Path::new(&input.path);
        if path.is_dir() {
            return ToolOutput::error(format!("{} is a directory", input.path));
        }
        if !path.exists() {
            return ToolOutput::error(format!(
                "{} does not exist; to create it, use `write`",
                input.path
            ));
        }
        if let Some(sandbox) = crate::security::sandbox::active()
            && let Err(e) = sandbox
                .check_read(path)
                .and_then(|()| sandbox.check_write(path))
        {
            return ToolOutput::error(e);
        }
        let _changing = self.files.changing(path).await;
        let before = match tokio::fs::read(path).await {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(_) => {
                    return ToolOutput::error(format!("{} is not a UTF-8 text file", input.path));
                }
            },
            Err(e) => return ToolOutput::error(format!("Cannot read {}: {e}", input.path)),
        };

        // `read` shows lines without their `\r`, so the model writes `\n`.
        let crlf = before.contains("\r\n") && !input.old_string.contains('\r');
        let (old, new) = if crlf {
            (
                input.old_string.replace('\n', "\r\n"),
                input.new_string.replace('\n', "\r\n"),
            )
        } else {
            (input.old_string, input.new_string)
        };
        // Non-blank snippets can be verified against the current bytes. A
        // whitespace-only snippet is too ambiguous to self-verify, so it still
        // requires a prior read (see `FileTracker::check_edit`).
        let exact = !old.trim().is_empty();
        let found = before.matches(&old).count();
        if found == 0 {
            return ToolOutput::error(format!(
                "`old_string` was not found in {}. It must match the file exactly, including \
                 whitespace, indentation and line endings, without the line-number prefix `read` \
                 shows. Check for trailing spaces or CRLF differences; use `grep`/`search` to \
                 locate a distinctive nearby line, then read only that range if you need the exact \
                 text. If `old_string` is only whitespace, include surrounding non-whitespace lines.",
                input.path
            ));
        }
        if found > 1 && !input.replace_all {
            return ToolOutput::error(format!(
                "`old_string` occurs {found} times in {}; include more surrounding lines so it \
                 matches once, or set `replace_all: true` to replace all {found} occurrences",
                input.path
            ));
        }
        let whole = match self.files.check_edit(path, before.as_bytes(), exact) {
            Ok(whole) => whole,
            Err(e) => return ToolOutput::error(e),
        };
        let after = if found == 1 {
            before.replacen(&old, &new, 1)
        } else {
            before.replace(&old, &new)
        };
        crate::session::checkpoint::before_change(path).await;
        if let Err(e) = super::write_atomic(path, after.as_bytes()).await {
            return ToolOutput::error(format!("Cannot write {}: {e}", input.path));
        }
        crate::session::checkpoint::after_change(path, after.as_bytes());
        self.files
            .record_written(path, &before, &after, whole || old == before);

        let line = before[..before.find(&old).unwrap_or(0)]
            .matches('\n')
            .count()
            + 1;
        let summary = match found {
            1 => format!("Edited {} at line {line}", input.path),
            n => format!(
                "Edited {}: replaced {n} occurrences, the first at line {line}",
                input.path
            ),
        };
        let notes = self.directory_notes(path);
        let mut output = ToolOutput::ok(summary).with_change(FileChange {
            path: input.path,
            before: Some(before),
            after,
        });
        if !notes.is_empty() {
            if super::spill::for_script() {
                output.notes = Some(notes);
            } else {
                output.content.push_str(&notes);
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_file(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    #[tokio::test]
    async fn not_found_error_suggests_whitespace_crlf_and_search() {
        let (_dir, path) = temp_file("alpha\nbeta\n");
        let tool = EditTool::new(FileTracker::default());
        let output = tool
            .run(json!({
                "path": path.to_string_lossy(),
                "old_string": "missing",
                "new_string": "found",
            }))
            .await;
        assert!(output.is_error);
        for needle in [
            "was not found",
            "whitespace, indentation and line endings",
            "CRLF",
            "use `grep`/`search`",
            "only whitespace",
        ] {
            assert!(
                output.content.contains(needle),
                "{needle}: {}",
                output.content
            );
        }
    }

    #[tokio::test]
    async fn multiple_matches_suggest_context_or_replace_all() {
        let (_dir, path) = temp_file("x = 1\nx = 2\n");
        let files = FileTracker::default();
        files.record(&path);
        let tool = EditTool::new(files);
        let output = tool
            .run(json!({
                "path": path.to_string_lossy(),
                "old_string": "x =",
                "new_string": "y =",
            }))
            .await;
        assert!(output.is_error);
        assert!(
            output.content.contains("occurs 2 times"),
            "{}",
            output.content
        );
        assert!(
            output.content.contains("replace_all: true"),
            "{}",
            output.content
        );

        let output = tool
            .run(json!({
                "path": path.to_string_lossy(),
                "old_string": "x =",
                "new_string": "y =",
                "replace_all": true,
            }))
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "y = 1\ny = 2\n");
    }

    #[tokio::test]
    async fn whitespace_only_old_string_requires_a_prior_read() {
        let (_dir, path) = temp_file("a\n\nb\n");
        let files = FileTracker::default();
        let tool = EditTool::new(files.clone());
        let input = || {
            json!({
                "path": path.to_string_lossy(),
                "old_string": "\n\n",
                "new_string": "\n",
            })
        };
        let output = tool.run(input()).await;
        assert!(output.is_error);
        assert!(
            output.content.contains("has not been read"),
            "{}",
            output.content
        );
        assert!(
            output.content.contains("whitespace-only"),
            "{}",
            output.content
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\n\nb\n");

        files.record(&path);
        let output = tool.run(input()).await;
        assert!(!output.is_error, "{}", output.content);
        // Only the first of the two blank-line matches is replaced.
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.starts_with("a\n"), "{after:?}");
        assert!(after.ends_with("b\n"), "{after:?}");
    }

    #[tokio::test]
    async fn empty_old_string_still_points_to_write() {
        let (_dir, path) = temp_file("alpha\n");
        let tool = EditTool::new(FileTracker::default());
        let output = tool
            .run(json!({
                "path": path.to_string_lossy(),
                "old_string": "",
                "new_string": "beta",
            }))
            .await;
        assert!(output.is_error);
        assert!(output.content.contains("use `write`"), "{}", output.content);
    }
}
