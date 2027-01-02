use std::path::Path;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{FileChange, FileTracker, Tool, ToolOutput, parse_input};

/// Creates or overwrites a file with the given contents.
pub struct WriteTool {
    files: FileTracker,
    documents: Option<std::sync::Arc<harness_workspace::documents::DocumentStore>>,
}

impl WriteTool {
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: String,
    content: String,
}

#[async_trait]
impl Tool for WriteTool {
    fn access(&self, input: &Value) -> super::scheduling::Access {
        super::scheduling::file_access(input)
    }

    fn normalize_input(&self, input: &mut Map<String, Value>) {
        super::rename(input, "file_path", "path");
    }

    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "Write `content` to a file, replacing it entirely. Use it to create a file, or to \
         rewrite one completely; to change part of a file use `edit`. Creates any missing \
         parent directories. An existing file must be known in full (including prior writes or paged reads), \
         and the write is refused if it changed since that read or was only partly read (a \
         partial read allows `edit` of the lines shown). Relative paths resolve against the \
         working directory."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path of the file to write."
                },
                "content": {
                    "type": "string",
                    "description": "The complete new contents of the file."
                }
            },
            "required": ["path", "content"],
            "additionalProperties": false
        })
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let mut input: Input = parse_input!(input);
        input.path = super::workdir::resolve(&input.path);
        let path = Path::new(&input.path);
        if let Err(e) = crate::subagent::worktree::check_write(path) {
            return ToolOutput::error(e);
        }
        if let Some(documents) = &self.documents
            && let Err(e) = documents.check_direct_write(path)
        {
            return ToolOutput::error(e);
        }
        if path.is_dir() {
            return ToolOutput::error(format!("{} is a directory", input.path));
        }
        if let Some(sandbox) = crate::security::sandbox::active()
            && let Err(e) = sandbox.check_write(path)
        {
            return ToolOutput::error(e);
        }
        let _changing = self.files.changing(path).await;
        if let Err(e) = self.files.check_writable_whole(path) {
            return ToolOutput::error(e);
        }

        // Kept for the diff shown to the user.
        let before = match tokio::fs::read(path).await {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(_) => None,
        };
        crate::session::checkpoint::before_change(path).await;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            return ToolOutput::error(format!("Cannot create {}: {e}", parent.display()));
        }
        if let Err(e) = super::write_atomic(path, input.content.as_bytes()).await {
            return ToolOutput::error(format!("Cannot write {}: {e}", input.path));
        }
        crate::session::checkpoint::after_change(path, input.content.as_bytes());
        // The model knows the new contents, so further writes are allowed.
        self.files.record_written(
            path,
            before.as_deref().unwrap_or_default(),
            &input.content,
            true,
        );

        let verb = if before.is_some() {
            "Updated"
        } else {
            "Created"
        };
        let summary = format!(
            "{verb} {} ({} lines, {} bytes)",
            input.path,
            input.content.lines().count(),
            input.content.len()
        );
        ToolOutput::ok(summary).with_change(FileChange {
            path: input.path,
            before,
            after: input.content,
        })
    }
}
