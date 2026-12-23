//! Native authoring of new, editable Office documents.
//!
//! The model describes *what* to say with a small semantic vocabulary (slide
//! layouts, report blocks, typed sheets). Typography, color, spacing and text
//! fitting belong to the renderers, so output looks designed without the model
//! drawing anything.

mod chart;
mod docx;
mod emf;
mod formula;
mod ooxml;
mod pptx;
mod xlsx;

#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use self::ooxml::Theme;
use super::{FileChange, Tool, ToolOutput, parse_input};

/// Bounds on the whole document model.
const MAX_TOTAL_CHARS: usize = 1_000_000;
const MAX_VALUES: usize = 200_000;

const DESCRIPTION: &str = r#"Create a designed, editable .docx, .pptx or .xlsx. Always use this for new Office files instead of pandoc or scripts: layout, typography, colors and text fitting are handled for you. You supply content. Text accepts **bold**, `code` and [label](https://url). `?` marks optional fields.

pptx document: {title, subtitle?, kicker?, author?, date?, slides:[...]}. The cover is generated from these, so do not repeat it. Every slide: {type, title, kicker?, lead? (one-line takeaway), source?} plus:
- bullets {bullets:[..], callout?}
- cards {items:[{title,text}] 2-6}
- stats {stats:[{value,label,note?}] 1-5, bullets?}
- compare {left:{title,bullets}, right:{title,bullets}}  (the right side is emphasized: put the new or recommended one there)
- table {headers, rows:[[str]] max 14}
- chart {chart, bullets?}
- timeline {items:[{title,text}] 2-6}  (also processes and steps)
- agenda {items:[str]}, section {}, quote {quote, by?} (title not needed), closing {}
Make good decks: titles state the conclusion, vary layouts (prefer stats, cards, chart, timeline, compare, table over plain bullets), keep text short.

docx document: {title, subtitle?, kicker?, author?, date?, cover?:bool, toc?:bool, blocks:[{type,...}]}. The title opens the first page and long reports get contents by themselves; set cover (a full dark page) only if the user wants one. Blocks: heading {text, level 1-3}; paragraph {text}; bullets|numbered {items} (two leading spaces nest); table {headers, rows, caption?}; stats {stats}; cards {items:[{title,text}]}; compare {left,right} as in pptx; timeline {items:[{title,text}]}; callout {text, title?, tone?: info|success|warning|danger}; quote {text, by?}; code {text}; chart {chart, caption?}; page_break {}.
Make good reports: open with the conclusion, then stats; lists whose items all read "**term**: text" are set as cards, rows or steps; tables of scores or other measurements get bars, so keep one unit per column and notes out of the figures. Do not use page_break to separate sections, and do not repeat the title as a heading.

chart: {kind: column|bar|line|pie|doughnut, categories:[str], series:[{name, values:[number|null]}]}

xlsx document: {title?, author?, sheets:[{name, title?, note?, columns:[{name, format?: general|text|integer|decimal|percent|date|cny|usd, total?: sum|average, bar?: bool}], rows:[[value]], chart?: {kind, x: column name, y:[column names]}}]}. percent is a fraction (0.25), date is "YYYY-MM-DD", a formula is {"formula":"B{row}*C{row}"} where {row} is the current row; strings are never formulas."#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: String,
    format: Format,
    document: Value,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    overwrite: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Docx,
    Xlsx,
    Pptx,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Format::Docx => "docx",
            Format::Xlsx => "xlsx",
            Format::Pptx => "pptx",
        }
    }
}

/// Rejects oversized models and characters XML cannot carry.
fn check(value: &Value, chars: &mut usize, values: &mut usize) -> Result<()> {
    *values += 1;
    ensure!(*values <= MAX_VALUES, "document has too many values");
    match value {
        Value::String(text) => {
            *chars += text.chars().count();
            ensure!(*chars <= MAX_TOTAL_CHARS, "document has too much text");
            ensure!(
                text.chars().all(|c| matches!(c as u32, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)),
                "document text contains an XML-invalid character"
            );
        }
        Value::Array(items) => {
            for item in items {
                check(item, chars, values)?;
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                check(item, chars, values)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Builds the file's bytes and a one-line summary.
fn render(format: Format, mut document: Value, theme: Theme) -> Result<(Vec<u8>, String)> {
    // Some models send the nested object as a JSON string.
    if let Value::String(text) = &document {
        document = serde_json::from_str(text).context("document must be a JSON object")?;
    }
    check(&document, &mut 0, &mut 0)?;
    match format {
        Format::Docx => docx::render(document, theme),
        Format::Pptx => pptx::render(document, theme),
        Format::Xlsx => xlsx::render(document, theme),
    }
}

/// Writes beside the target first, so a failure leaves no partial file.
fn save(path: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let mut temp = NamedTempFile::new_in(parent)
        .with_context(|| format!("create temporary file in {}", parent.display()))?;
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .with_context(|| format!("write temporary Office file in {}", parent.display()))?;
    if overwrite {
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    }
    .map_err(|e| e.error)
    .with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

pub struct OfficeCreateTool {
    files: super::FileTracker,
}

impl OfficeCreateTool {
    pub fn new(files: super::FileTracker) -> Self {
        Self { files }
    }
}

#[async_trait]
impl Tool for OfficeCreateTool {
    fn name(&self) -> &str {
        "office_create"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["path", "format", "document"],
            "properties": {
                "path": {"type": "string", "description": "Output path ending in the format's extension."},
                "format": {"type": "string", "enum": ["docx", "pptx", "xlsx"]},
                "theme": {"type": "string", "enum": Theme::NAMES, "description": "Default clay: warm paper, serif titles, terracotta accent."},
                "overwrite": {"type": "boolean", "default": false},
                "document": {"type": "object", "description": "The model for this format, as described above."}
            }
        })
    }

    fn access(&self, input: &Value) -> super::scheduling::Access {
        super::scheduling::file_access(&json!({"path":input["path"]}))
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: Input = match parse_input(input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let path = PathBuf::from(super::workdir::resolve(&input.path));
        if let Err(e) = crate::subagent::worktree::check_write(&path) {
            return ToolOutput::error(e);
        }
        if let Some(sandbox) = crate::security::sandbox::active()
            && let Err(e) = sandbox.check_write(&path)
        {
            return ToolOutput::error(e);
        }
        let name = input.theme.as_deref().unwrap_or(Theme::DEFAULT);
        let Some(theme) = Theme::named(name) else {
            return ToolOutput::error(format!(
                "theme must be one of {} (got {name:?})",
                Theme::NAMES.join(", ")
            ));
        };
        let expected = input.format.extension();
        if !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(expected))
        {
            return ToolOutput::error(format!(
                "path extension must be .{expected} for format {expected}"
            ));
        }
        if path.is_dir() {
            return ToolOutput::error(format!("{} is a directory", path.display()));
        }
        let _changing = self.files.changing().await;
        if path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return ToolOutput::error(format!(
                "{} is a symlink; choose a regular output path",
                path.display()
            ));
        }
        let existed = path.exists();
        if existed {
            if !input.overwrite {
                return ToolOutput::error(format!(
                    "{} already exists; set overwrite=true to replace it",
                    path.display()
                ));
            }
            if let Err(e) = self.files.check_writable_whole(&path) {
                return ToolOutput::error(format!(
                    "{} already exists and cannot be safely replaced: {e}; create a new Office path instead",
                    path.display()
                ));
            }
        }
        crate::session::checkpoint::before_change(&path).await;
        let (format, document, overwrite) = (input.format, input.document, input.overwrite);
        let target = path.clone();
        let result = tokio::task::spawn_blocking(move || {
            let (bytes, summary) = render(format, document, theme)?;
            save(&target, &bytes, overwrite)?;
            anyhow::Ok(summary)
        })
        .await;
        match result {
            Ok(Ok(summary)) => {
                self.files.record(&path);
                let path = path.display().to_string();
                ToolOutput::ok(format!("Created {path} — {summary}")).with_change(FileChange {
                    before: existed.then(|| format!("[existing binary file: {path}]")),
                    after: "[binary Office document generated]".into(),
                    path,
                })
            }
            Ok(Err(e)) => ToolOutput::error(format!("{e:#}")),
            Err(e) => ToolOutput::error(format!("office_create failed: {e}")),
        }
    }
}
