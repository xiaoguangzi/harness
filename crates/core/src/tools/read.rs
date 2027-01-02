use std::hash::Hasher;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::AsyncBufReadExt;

use super::{FileTracker, Tool, ToolOutput, parse_input};

const DEFAULT_LIMIT: usize = 700;
const SCRIPT_LIMIT: usize = 2000;
const PREVIEW_BYTES: usize = 50_000;
const MAX_LINE_CHARS: usize = 2000;
/// One read returns about this much (some 64k tokens) at most, whatever
/// `limit` says: 2000 lines of 2000 characters would be 4 MB, more than
/// most context windows hold.
const MAX_OUTPUT_BYTES: usize = 256_000;

/// Reads a text file and returns it with line numbers (`cat -n` style).
pub struct ReadTool {
    files: FileTracker,
    /// Whether the model reads PDFs natively (else PDFs are extracted to text).
    multimodal: bool,
}

impl ReadTool {
    pub fn new(files: FileTracker) -> Self {
        Self::new_with(files, true)
    }

    pub fn new_with(files: FileTracker, multimodal: bool) -> Self {
        Self { files, multimodal }
    }

    /// The notes of the subdirectories `path` is in, below the working
    /// directory (whose own are in the system prompt), that the model has
    /// not seen yet.
    fn directory_notes(&self, path: &std::path::Path) -> String {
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
    offset: Option<usize>,
    limit: Option<usize>,
    column: Option<usize>,
    raw: Option<bool>,
    meta: Option<bool>,
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn description(&self) -> &str {
        "Read a text file and return its contents with 1-based line numbers. \
         In code the default result is a string. Use raw:true for unnumbered lines and meta:true for separate paging notes. \
         Default preview: 700 lines or about 50 kB (2000 lines inside code). Use `offset` and \
         `limit` to target a range; an explicit limit allows up to about 256 kB. \
         Lines longer than 2000 characters are truncated with a note giving the `column` to pass \
         to continue from; `column` starts each shown line at that 1-based character. \
         Set `meta: true` to get JSON with `text`, `total_lines`, `shown_range`, `next_offset`, \
         `line_truncated`, `next_column` and `file_stamp` instead of plain text. \
         If you already read this file and it has not changed, do not read it again. \
         Reading only part of a file allows `edit` of the lines shown, but not replacing it \
         with `write`: read all of it before overwriting it. \
         Office files (docx/xlsx/pptx, plus doc/xls/ppt/odt/ods/odp/rtf converted with \
         LibreOffice when available) are extracted to line-numbered Markdown-ish text: \
         headings, paragraphs, tables, spreadsheet cells with formulas and cached values, \
         slides with charts and speaker notes; `offset` and `limit` page through the extraction. \
         Images (png, jpg, gif, webp, up to 3.75 MB) and PDFs (up to 20 MB) are returned \
         for you to view; a PDF above the limit, or on a model without PDF input, is \
         extracted to text with `pdftotext`. `offset` and `limit` do not apply to them. \
         Relative paths resolve against the working directory."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path of the file to read."
                },
                "offset": {
                    "type": "integer",
                    "description": "1-based line number to start from (default 1)."
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum lines to return. Request only the relevant range."
                },
                "column": {
                    "type": "integer",
                    "description": "1-based character column to start each shown line from (default 1). Use the column from a truncated-line note to read the rest of a long line."
                },
                "raw": {
                    "type": "boolean",
                    "description": "Omit line numbers. Combine with meta:true for clean text without paging or truncation markers. Line endings normalized to LF."
                },
                "meta": {
                    "type": "boolean",
                    "description": "Return structured JSON metadata (text, total_lines, shown_range, next_offset, line_truncated, next_column, file_stamp) instead of plain numbered text."
                }
            },
            "required": ["path"],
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
        super::rename(input, "file_path", "path");
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let mut input: Input = parse_input!(input);
        input.path = super::workdir::resolve(&input.path);

        if let Some(sandbox) = crate::security::sandbox::active()
            && let Err(e) = sandbox.check_read(input.path.as_ref())
        {
            return ToolOutput::error(e);
        }
        let path: &std::path::Path = input.path.as_ref();
        let offset = input.offset.unwrap_or(1).max(1);
        let column = input.column.unwrap_or(1).max(1);
        let raw = input.raw.unwrap_or(false);
        let meta = input.meta.unwrap_or(false);
        let script = super::spill::for_script();
        let limit = input
            .limit
            .unwrap_or(if script { SCRIPT_LIMIT } else { DEFAULT_LIMIT })
            .clamp(1, MAX_OUTPUT_BYTES);
        let budget = if script || input.limit.is_some() {
            MAX_OUTPUT_BYTES
        } else {
            PREVIEW_BYTES
        };
        if let Ok(meta_data) = std::fs::metadata(path) {
            if super::office::is_office(path) {
                let path_buf = path.to_path_buf();
                let extracted =
                    match tokio::task::spawn_blocking(move || super::office::extract(&path_buf))
                        .await
                    {
                        Ok(Ok(text)) => text,
                        Ok(Err(e)) => return ToolOutput::error(format!("{}: {e}", input.path)),
                        Err(e) => {
                            return ToolOutput::error(format!(
                                "{}: Office extraction failed: {e}",
                                input.path
                            ));
                        }
                    };
                let page = ExtractedPage {
                    offset,
                    limit,
                    budget,
                    script,
                    column,
                    raw,
                    meta,
                };
                return self.extracted_output(path, &input.path, extracted, &page);
            }
            let is_pdf = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if is_pdf && (!self.multimodal || meta_data.len() > crate::mentions::MAX_PDF_BYTES) {
                let path_buf = path.to_path_buf();
                let extracted = match tokio::task::spawn_blocking(move || {
                    super::office::extract_pdf_text(&path_buf)
                })
                .await
                {
                    Ok(Ok(text)) => text,
                    Ok(Err(e)) => return ToolOutput::error(format!("{}: {e}", input.path)),
                    Err(e) => {
                        return ToolOutput::error(format!(
                            "{}: PDF text extraction failed: {e}",
                            input.path
                        ));
                    }
                };
                let page = ExtractedPage {
                    offset,
                    limit,
                    budget,
                    script,
                    column,
                    raw,
                    meta,
                };
                return self.extracted_output(path, &input.path, extracted, &page);
            }
            if let Some(media) = crate::mentions::media_block(path, &input.path, meta_data.len()) {
                return match media {
                    Ok((label, block)) => ToolOutput {
                        images: vec![block],
                        ..ToolOutput::ok(label)
                    },
                    Err(e) => ToolOutput::error(format!("{}: {e}", input.path)),
                };
            }
        }
        let window = match read_window(&input.path, offset, limit, budget, column).await {
            Ok(w) => w,
            Err(e) => return ToolOutput::error(e),
        };
        if window.total == 0 {
            self.files.remember(path, Some(window.stamp), true, None);
            return ToolOutput::ok(format!("({} is empty)", input.path));
        }
        if offset > window.total {
            return self.output(
                format!(
                    "({} has only {} lines; offset {offset} is past the end)",
                    input.path, window.total
                ),
                self.directory_notes(path),
                script,
            );
        }
        let lines = window.lines.iter().map(String::as_str);
        match render(
            lines,
            offset,
            limit,
            window.total,
            budget,
            column,
            TextMode::new(raw, meta),
        ) {
            Ok(rendered) => {
                let page = (offset, rendered.last, window.total);
                self.files
                    .remember(path, Some(window.stamp), false, Some(page));
                self.page_output(
                    path,
                    &input.path,
                    offset,
                    window.total,
                    rendered,
                    Some(&window.stamp),
                    meta,
                    script,
                )
            }
            Err(e) => ToolOutput::error(format!("{}: {e}", input.path)),
        }
    }
}

/// How much of an extracted document to render.
struct ExtractedPage {
    offset: usize,
    limit: usize,
    budget: usize,
    script: bool,
    column: usize,
    raw: bool,
    meta: bool,
}

impl ReadTool {
    /// Formats text extracted from a binary document (Office or PDF) like a
    /// text read, with line numbers and paging, without marking the binary
    /// file as editable by `edit`/`write`.
    fn extracted_output(
        &self,
        path: &std::path::Path,
        input_path: &str,
        text: String,
        page: &ExtractedPage,
    ) -> ToolOutput {
        if text.trim().is_empty() {
            return ToolOutput::ok(format!("({input_path} has no extractable text)"));
        }
        let total = text.lines().count();
        if page.offset > total {
            return self.output(
                format!(
                    "({input_path} has only {total} lines; offset {} is past the end)",
                    page.offset
                ),
                self.directory_notes(path),
                page.script,
            );
        }
        let lines = text.lines().skip(page.offset - 1).take(page.limit);
        match render(
            lines,
            page.offset,
            page.limit,
            total,
            page.budget,
            page.column,
            TextMode::new(page.raw, page.meta),
        ) {
            Ok(rendered) => {
                let stamp = std::fs::metadata(path)
                    .ok()
                    .map(|meta| super::Stamp::new(&meta, None));
                self.page_output(
                    path,
                    input_path,
                    page.offset,
                    total,
                    rendered,
                    stamp.as_ref(),
                    page.meta,
                    page.script,
                )
            }
            Err(e) => ToolOutput::error(format!("{input_path}: {e}")),
        }
    }

    /// Attaches directory notes to a read's output: kept apart for a `code`
    /// script, so a script that only prints part of the file still passes
    /// them on; appended to the text for a direct call.
    fn output(&self, out: String, notes: String, script: bool) -> ToolOutput {
        if notes.is_empty() {
            ToolOutput::ok(out)
        } else if script {
            ToolOutput {
                notes: Some(notes),
                ..ToolOutput::ok(out)
            }
        } else {
            ToolOutput::ok(out + &notes)
        }
    }

    /// Plain numbered text by default, or structured metadata when `meta`
    /// is requested; `code` scripts receive that object as JSON.
    #[allow(clippy::too_many_arguments)]
    fn page_output(
        &self,
        path: &std::path::Path,
        input_path: &str,
        offset: usize,
        total: usize,
        rendered: Rendered,
        stamp: Option<&super::Stamp>,
        want_meta: bool,
        script: bool,
    ) -> ToolOutput {
        let notes = self.directory_notes(path);
        if !want_meta {
            return self.output(rendered.out, notes, script);
        }
        let mut meta = json!({
            "path": input_path,
            "text": rendered.out,
            "total_lines": total,
            "shown_range": [offset, rendered.last],
            "next_offset": (rendered.last < total).then_some(rendered.last + 1),
            "line_truncated": rendered.line_truncated,
            "next_column": rendered.next_column,
            "file_stamp": stamp.map(stamp_text),
        });
        if !notes.is_empty() && script {
            meta["notes"] = json!(notes);
        }
        let mut output = ToolOutput::ok(meta.to_string()).with_value(meta);
        if !notes.is_empty() && script {
            output.notes = Some(notes);
        }
        output
    }
}

/// A stable label for a file's content stamp, for `meta` output.
fn stamp_text(stamp: &super::Stamp) -> String {
    match stamp.hash {
        Some(hash) => format!("{}:{hash:016x}", stamp.len),
        None => {
            let nanos = stamp
                .modified
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}:{nanos}", stamp.len)
        }
    }
}

/// Lines `offset..offset + limit` of a file, and its line count.
struct Window {
    stamp: super::Stamp,
    lines: Vec<String>,
    total: usize,
}

/// Reads a file in chunks, keeping only the requested lines, and only the
/// start of a line too long to show (from `column`), so no file is held in
/// memory whole.
async fn read_window(
    path: &str,
    offset: usize,
    limit: usize,
    budget: usize,
    column: usize,
) -> Result<Window, String> {
    // More than enough bytes for `MAX_LINE_CHARS` characters, so `render`
    // still marks a cut line as truncated.
    const MAX_LINE_BYTES: usize = (MAX_LINE_CHARS + 1) * 4;
    let cannot = |e: std::io::Error| format!("Cannot read {path}: {e}");
    let file = tokio::fs::File::open(path).await.map_err(cannot)?;
    let meta = file.metadata().await.map_err(cannot)?;
    let mut hash = (meta.len() <= super::HASHED_BYTES).then(std::hash::DefaultHasher::new);
    let mut reader = tokio::io::BufReader::with_capacity(64 * 1024, file);
    let wanted = offset - 1..(offset - 1).saturating_add(limit);
    let mut lines = Vec::new();
    let mut kept = 0;
    // The line being read, if it is wanted; its index; the last byte seen.
    let (mut line, mut index, mut last) = (Vec::new(), 0, None);
    // Characters seen in this line so far, to skip up to `column`.
    let mut seen_chars = 0usize;
    let take_line = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line).into_owned();
        line.clear();
        text
    };
    loop {
        let chunk = reader.fill_buf().await.map_err(cannot)?;
        if chunk.is_empty() {
            break;
        }
        if let Some(hasher) = &mut hash {
            hasher.write(chunk);
        }
        if chunk.contains(&0) {
            return Err(format!("{path} looks like a binary file"));
        }
        let mut pieces = chunk.split(|&b| b == b'\n').peekable();
        while let Some(piece) = pieces.next() {
            if wanted.contains(&index) && kept < budget && line.len() < MAX_LINE_BYTES {
                for &byte in piece {
                    if (byte & 0xC0) != 0x80 {
                        seen_chars += 1;
                    }
                    if seen_chars >= column && line.len() < MAX_LINE_BYTES {
                        line.push(byte);
                    }
                }
            }
            // The last piece runs on into the next chunk.
            if pieces.peek().is_none() {
                break;
            }
            if wanted.contains(&index) && kept < budget {
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                // A lower bound on rendered bytes, even for truncated lines.
                kept += 8 + line.len().min(MAX_LINE_CHARS);
                lines.push(take_line(&mut line));
            }
            seen_chars = 0;
            index += 1;
        }
        let n = chunk.len();
        last = chunk.last().copied();
        reader.consume(n);
    }
    // A last line without a newline counts too.
    if last.is_some_and(|b| b != b'\n') {
        if wanted.contains(&index) && kept < budget {
            lines.push(take_line(&mut line));
        }
        index += 1;
    }
    Ok(Window {
        stamp: super::Stamp::new(&meta, hash.map(|h| h.finish())),
        lines,
        total: index,
    })
}

/// Renders up to `limit` lines starting at 1-based `offset` in `cat -n`
/// style, noting when more lines remain. Errors if `offset` is past the end.
pub(crate) fn number_lines(text: &str, offset: usize, limit: usize) -> Result<String, String> {
    let offset = offset.max(1);
    let limit = limit.max(1);
    render(
        text.lines().skip(offset - 1).take(limit),
        offset,
        limit,
        text.lines().count(),
        MAX_OUTPUT_BYTES,
        1,
        TextMode::Numbered,
    )
    .map(|rendered| rendered.out)
}

#[derive(PartialEq)]
enum TextMode {
    Numbered,
    Unnumbered,
    Clean,
}

impl TextMode {
    fn new(raw: bool, meta: bool) -> Self {
        match (raw, meta) {
            (false, _) => Self::Numbered,
            (true, false) => Self::Unnumbered,
            (true, true) => Self::Clean,
        }
    }
}

/// What one rendered page shows.
struct Rendered {
    out: String,
    /// The last line shown (or `offset - 1` if none).
    last: usize,
    /// Whether any shown line was cut at `MAX_LINE_CHARS`.
    line_truncated: bool,
    /// The `column` that continues a cut line, when one was cut.
    next_column: Option<usize>,
}

/// Renders `lines`, which start at 1-based `offset` (at least 1) and are at
/// most `limit` (at least 1) of the `total`, as far as `budget` allows,
/// starting each line at 1-based character `column`. Always reports the
/// last line shown, even when a line was cut at `MAX_LINE_CHARS`, so paging
/// coverage is independent of inline truncation.
fn render<'a>(
    lines: impl Iterator<Item = &'a str>,
    offset: usize,
    limit: usize,
    total: usize,
    budget: usize,
    column: usize,
    mode: TextMode,
) -> Result<Rendered, String> {
    if offset > total {
        return Err(format!("offset {offset} is past the end ({total} lines)"));
    }

    let mut out = String::new();
    let mut last = offset - 1;
    let mut truncated = false;
    for line in lines.take(limit) {
        // At least one line, so paging on always gets further.
        if out.len() >= budget {
            break;
        }
        last += 1;
        if mode == TextMode::Numbered {
            out.push_str(&format!("{last:>6}\t"));
        }
        if let Some((cut, _)) = line.char_indices().nth(MAX_LINE_CHARS) {
            truncated = true;
            out.push_str(&line[..cut]);
            if mode != TextMode::Clean {
                out.push_str(&format!(
                    "... [line truncated; use column={} to continue]",
                    column.saturating_add(MAX_LINE_CHARS)
                ));
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if last < total && mode != TextMode::Clean {
        out.push_str(&format!(
            "... [showing lines {offset}-{last} of {total}; use offset={} to continue]\n",
            last + 1
        ));
    }
    Ok(Rendered {
        out,
        last,
        line_truncated: truncated,
        next_column: truncated.then(|| column.saturating_add(MAX_LINE_CHARS)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn raw_read_keeps_indentation_and_separates_paging() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("helper.py");
        std::fs::write(&path, "def f():\n    pass\n# more").unwrap();
        let tool = ReadTool::new(FileTracker::default());
        let page = tool
            .run(json!({"path":path,"raw":true,"meta":true,"limit":2}))
            .await;
        let value: serde_json::Value = serde_json::from_str(&page.content).unwrap();
        assert_eq!(value["text"], "def f():\n    pass\n");
        assert_eq!(value["next_offset"], 3);
        let plain = tool.run(json!({"path":path,"raw":true})).await;
        assert!(plain.content.starts_with("def f():"));
    }

    #[tokio::test]
    async fn paging_through_a_long_line_file_makes_it_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.txt");
        let mut content = String::new();
        for i in 0..6 {
            if i == 2 {
                content.push_str(&"x".repeat(2500));
            } else {
                content.push_str(&format!("line {i}"));
            }
            content.push('\n');
        }
        std::fs::write(&path, &content).unwrap();
        let files = FileTracker::default();
        let tool = ReadTool::new(files.clone());
        let p = path.display().to_string();
        let total = content.lines().count();
        for offset in (1..=total).step_by(2) {
            let out = tool
                .run(json!({"path": &p, "offset": offset, "limit": 2}))
                .await;
            assert!(!out.is_error, "{}", out.content);
        }
        assert_eq!(files.check_writable_whole(&path), Ok(()));
    }

    #[tokio::test]
    async fn column_continues_a_long_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("longline.txt");
        let line = format!("{}END", "a".repeat(2500));
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let files = FileTracker::default();
        let tool = ReadTool::new(files);
        let p = path.display().to_string();
        let first = tool.run(json!({"path": &p, "offset": 1, "limit": 1})).await;
        assert!(!first.is_error, "{}", first.content);
        assert!(first.content.contains("... [line truncated"));
        assert!(first.content.contains("column=2001"));
        assert!(!first.content.contains("END"));
        let rest = tool
            .run(json!({"path": &p, "offset": 1, "limit": 1, "column": 2001}))
            .await;
        assert!(!rest.is_error, "{}", rest.content);
        assert!(rest.content.contains(&format!("{}END", "a".repeat(500))));
        assert!(!rest.content.contains("line truncated"));
    }

    #[tokio::test]
    async fn meta_returns_structured_metadata_for_code_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.txt");
        let long = "z".repeat(2100);
        std::fs::write(&path, format!("{long}\nsecond\n")).unwrap();
        let files = FileTracker::default();
        let tool = ReadTool::new(files);
        let p = path.display().to_string();
        let out = crate::tools::spill::whole(
            tool.run(json!({"path": &p, "offset": 1, "limit": 1, "meta": true})),
        )
        .await;
        assert!(!out.is_error, "{}", out.content);
        let meta: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(meta["total_lines"], json!(2));
        assert_eq!(meta["shown_range"], json!([1, 1]));
        assert_eq!(meta["next_offset"], json!(2));
        assert_eq!(meta["line_truncated"], json!(true));
        assert_eq!(meta["next_column"], json!(2001));
        assert!(meta["file_stamp"].as_str().is_some_and(|s| !s.is_empty()));
        let value = out
            .value
            .as_deref()
            .expect("code scripts get structured metadata");
        assert_eq!(value["total_lines"], json!(2));
        assert_eq!(value["next_offset"], json!(2));
    }
}
