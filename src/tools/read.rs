use async_trait::async_trait;
use tokio::io::AsyncBufReadExt;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{FileTracker, Tool, ToolOutput, parse_input};

const DEFAULT_LIMIT: usize = 120;
const SCRIPT_LIMIT: usize = 2000;
const PREVIEW_BYTES: usize = 12_000;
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
            let label = note.strip_prefix(&root).unwrap_or(&note).display().to_string();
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
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn description(&self) -> &str {
        "Read a text file and return its contents with 1-based line numbers. \
         Default preview: 120 lines or about 12 kB (2000 lines inside code). Use `offset` and \
         `limit` to target a range; an explicit limit allows up to about 256 kB. \
         Lines longer than 2000 characters are truncated. \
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
                }
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn read_only(&self) -> bool {
        true
    }

    fn normalize_input(&self, input: &mut Map<String, Value>) {
        super::rename(input, "file_path", "path");
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let mut input: Input = match parse_input(input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        input.path = super::workdir::resolve(&input.path);

        if let Some(sandbox) = crate::security::sandbox::active()
            && let Err(e) = sandbox.check_read(input.path.as_ref())
        {
            return ToolOutput::error(e);
        }
        let path: &std::path::Path = input.path.as_ref();
        let offset = input.offset.unwrap_or(1).max(1);
        let script = super::spill::for_script();
        let limit = input.limit.unwrap_or(if script { SCRIPT_LIMIT } else { DEFAULT_LIMIT }).clamp(1, MAX_OUTPUT_BYTES);
        let budget = if script || input.limit.is_some() { MAX_OUTPUT_BYTES } else { PREVIEW_BYTES };
        if let Ok(meta) = std::fs::metadata(path) {
            if super::office::is_office(path) {
                let path_buf = path.to_path_buf();
                let extracted = match tokio::task::spawn_blocking(move || super::office::extract(&path_buf)).await {
                    Ok(Ok(text)) => text,
                    Ok(Err(e)) => return ToolOutput::error(format!("{}: {e}", input.path)),
                    Err(e) => return ToolOutput::error(format!("{}: Office extraction failed: {e}", input.path)),
                };
                let page = ExtractedPage { offset, limit, budget, script };
                return self.extracted_output(path, &input.path, extracted, &page);
            }
            let is_pdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if is_pdf && (!self.multimodal || meta.len() > crate::mentions::MAX_PDF_BYTES) {
                let path_buf = path.to_path_buf();
                let extracted = match tokio::task::spawn_blocking(move || super::office::extract_pdf_text(&path_buf)).await {
                    Ok(Ok(text)) => text,
                    Ok(Err(e)) => return ToolOutput::error(format!("{}: {e}", input.path)),
                    Err(e) => return ToolOutput::error(format!("{}: PDF text extraction failed: {e}", input.path)),
                };
                let page = ExtractedPage { offset, limit, budget, script };
                return self.extracted_output(path, &input.path, extracted, &page);
            }
            if let Some(media) = crate::mentions::media_block(path, &input.path, meta.len()) {
                return match media {
                    Ok((label, block)) => ToolOutput { images: vec![block], ..ToolOutput::ok(label) },
                    Err(e) => ToolOutput::error(format!("{}: {e}", input.path)),
                };
            }
        }
        let window = match read_window(&input.path, offset, limit, budget).await {
            Ok(w) => w,
            Err(e) => return ToolOutput::error(e),
        };
        if window.total == 0 {
            self.files.record(input.path.as_ref());
            return ToolOutput::ok(format!("({} is empty)", input.path));
        }
        let lines = window.lines.iter().map(String::as_str);
        match render(lines, offset, limit, window.total, budget) {
            Ok((out, whole)) => {
                if whole {
                    self.files.record(input.path.as_ref());
                } else {
                    self.files.record_partial(input.path.as_ref());
                }
                let notes = self.directory_notes(path);
                if script && !notes.is_empty() {
                    ToolOutput { notes: Some(notes), ..ToolOutput::ok(out) }
                } else {
                    ToolOutput::ok(out + &notes)
                }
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
}

impl ReadTool {
    /// Formats text extracted from a binary document (Office or PDF) like a
    /// text read, with line numbers and paging, without marking the binary
    /// file as editable by `edit`/`write`.
    fn extracted_output(&self, path: &std::path::Path, input_path: &str, text: String, page: &ExtractedPage) -> ToolOutput {
        if text.trim().is_empty() {
            return ToolOutput::ok(format!("({input_path} has no extractable text)"));
        }
        let total = text.lines().count();
        let lines = text.lines().skip(page.offset - 1).take(page.limit);
        match render(lines, page.offset, page.limit, total, page.budget) {
            Ok((out, _)) => {
                let notes = self.directory_notes(path);
                if page.script && !notes.is_empty() {
                    ToolOutput { notes: Some(notes), ..ToolOutput::ok(out) }
                } else {
                    ToolOutput::ok(out + &notes)
                }
            }
            Err(e) => ToolOutput::error(format!("{input_path}: {e}")),
        }
    }
}

/// Lines `offset..offset + limit` of a file, and its line count.
struct Window {
    lines: Vec<String>,
    total: usize,
}

/// Reads a file in chunks, keeping only the requested lines, and only the
/// start of a line too long to show, so no file is held in memory whole.
async fn read_window(path: &str, offset: usize, limit: usize, budget: usize) -> Result<Window, String> {
    // More than enough bytes for `MAX_LINE_CHARS` characters, so `render`
    // still marks a cut line as truncated.
    const MAX_LINE_BYTES: usize = (MAX_LINE_CHARS + 1) * 4;
    let cannot = |e: std::io::Error| format!("Cannot read {path}: {e}");
    let file = tokio::fs::File::open(path).await.map_err(cannot)?;
    let mut reader = tokio::io::BufReader::with_capacity(64 * 1024, file);
    let wanted = offset - 1..(offset - 1).saturating_add(limit);
    let mut lines = Vec::new();
    let mut kept = 0;
    // The line being read, if it is wanted; its index; the last byte seen.
    let (mut line, mut index, mut last) = (Vec::new(), 0, None);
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
        if chunk.contains(&0) {
            return Err(format!("{path} looks like a binary file"));
        }
        let mut pieces = chunk.split(|&b| b == b'\n').peekable();
        while let Some(piece) = pieces.next() {
            if wanted.contains(&index) && kept < budget {
                let room = MAX_LINE_BYTES.saturating_sub(line.len());
                line.extend_from_slice(&piece[..piece.len().min(room)]);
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
    Ok(Window { lines, total: index })
}

/// Renders up to `limit` lines starting at 1-based `offset` in `cat -n`
/// style, noting when more lines remain. Errors if `offset` is past the end.
pub(crate) fn number_lines(text: &str, offset: usize, limit: usize) -> Result<String, String> {
    let offset = offset.max(1);
    let limit = limit.max(1);
    render(text.lines().skip(offset - 1).take(limit), offset, limit, text.lines().count(), MAX_OUTPUT_BYTES).map(|(out, _)| out)
}

/// Renders `lines`, which start at 1-based `offset` (at least 1) and are at
/// most `limit` (at least 1) of the `total`, as far as [`MAX_OUTPUT_BYTES`]
/// allows. Also says whether that showed the whole file, every line whole.
fn render<'a>(
    lines: impl Iterator<Item = &'a str>,
    offset: usize,
    limit: usize,
    total: usize,
    budget: usize,
) -> Result<(String, bool), String> {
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
        let line = match line.char_indices().nth(MAX_LINE_CHARS) {
            Some((cut, _)) => {
                truncated = true;
                format!("{}... [line truncated]", &line[..cut])
            }
            None => line.to_string(),
        };
        last += 1;
        out.push_str(&format!("{last:>6}\t{line}\n"));
    }
    if last < total {
        out.push_str(&format!(
            "... [showing lines {offset}-{last} of {total}; use offset={} to continue]\n",
            last + 1
        ));
    }
    Ok((out, offset == 1 && last == total && !truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn file_with(content: &[u8]) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(content).unwrap();
        f
    }

    fn read_tool() -> ReadTool {
        ReadTool::new(FileTracker::default())
    }

    fn path(f: &tempfile::NamedTempFile) -> String {
        f.path().to_str().unwrap().to_string()
    }

    #[test]
    fn shows_each_subdirectory_s_notes_once() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir_all(root.join("crates/core/src")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "top").unwrap();
        std::fs::write(root.join("crates/AGENTS.md"), "crates").unwrap();
        std::fs::write(root.join("crates/core/AGENTS.md"), "core").unwrap();
        let files = FileTracker::default();
        let file = root.join("crates/core/src/lib.rs");
        let names = |notes: Vec<std::path::PathBuf>| -> Vec<String> {
            notes.iter().map(|n| n.strip_prefix(root).unwrap().display().to_string()).collect()
        };
        assert_eq!(names(files.new_notes(root, &file)), ["crates/AGENTS.md", "crates/core/AGENTS.md"], "not the root's");
        assert!(files.new_notes(root, &file).is_empty(), "shown once");
        assert!(files.new_notes(root, &root.join("crates/x.rs")).is_empty());
        assert!(files.new_notes(root, std::path::Path::new("/elsewhere/AGENTS.md")).is_empty());
        files.retain(&[]);
        assert_eq!(files.new_notes(root, &file).len(), 2, "again after a compaction");

        let notes = crate::prompt::directory_notes(&root.join("crates/core/AGENTS.md"), "crates/core/AGENTS.md").unwrap();
        assert!(notes.starts_with("`crates/core/AGENTS.md` applies under `crates/core/`"), "{notes}");
        assert!(notes.ends_with("<agents-md>\ncore\n</agents-md>"), "{notes}");
    }

    #[tokio::test]
    async fn returns_images_and_pdfs_as_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("shot.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let out = read_tool().run(json!({"path": png})).await;
        assert!(!out.is_error && out.content.ends_with("shot.png (image, 12 B)"), "{}", out.content);
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.images[0]["type"], "image");
        assert_eq!(out.images[0]["source"]["media_type"], "image/png");

        let pdf = dir.path().join("spec.PDF");
        std::fs::write(&pdf, b"%PDF-1.4").unwrap();
        let out = read_tool().run(json!({"path": pdf})).await;
        assert_eq!(out.images[0]["type"], "document");
        assert_eq!(out.images[0]["source"]["media_type"], "application/pdf");

        let big = dir.path().join("big.jpg");
        std::fs::write(&big, vec![0u8; 4_000_000]).unwrap();
        let out = read_tool().run(json!({"path": big})).await;
        assert!(out.is_error && out.content.contains("limit"), "{}", out.content);
    }

    #[tokio::test]
    async fn numbers_lines() {
        let f = file_with(b"a\nb\nc\n");
        let out = read_tool().run(json!({"path": path(&f)})).await;
        assert_eq!(out, ToolOutput::ok("     1\ta\n     2\tb\n     3\tc\n"));
    }

    #[tokio::test]
    async fn pages_with_offset_and_limit() {
        let f = file_with(b"a\nb\nc\nd\n");
        let out = read_tool().run(json!({"path": path(&f), "offset": 2, "limit": 2})).await;
        assert!(!out.is_error);
        assert!(out.content.starts_with("     2\tb\n     3\tc\n"));
        assert!(out.content.contains("use offset=4 to continue"));
    }

    #[tokio::test]
    async fn preview_is_small_and_explicit_reads_still_allow_replacements() {
        let f = file_with("line\n".repeat(400).as_bytes());
        let files = FileTracker::default();
        let tool = ReadTool::new(files.clone());
        let out = tool.run(json!({"path": path(&f)})).await;
        assert!(out.content.contains("lines 1-120 of 400"));
        assert!(files.check_writable(f.path()).is_ok());
        assert!(files.check_writable_whole(f.path()).is_err());
        let out = tool.run(json!({"path":path(&f),"limit":400})).await;
        assert!(out.content.contains("400\tline"));
        assert!(files.check_writable_whole(f.path()).is_ok());
        let long = file_with(format!("{}\n", "a".repeat(1000)).repeat(200).as_bytes());
        let out = tool.run(json!({"path":path(&long)})).await;
        assert!(out.content.len() < PREVIEW_BYTES + 1200 && out.content.contains("to continue"));
    }

    #[tokio::test]
    async fn stops_at_the_output_limit_and_says_where_to_continue() {
        // 2000 lines of 1000 characters: 2 MB, of which one read returns about 256 kB.
        let line = "y".repeat(1000);
        let f = file_with(format!("{line}\n").repeat(2000).as_bytes());
        let out = read_tool().run(json!({"path": path(&f), "limit": 2000})).await;
        assert!(!out.is_error);
        assert!(out.content.len() < MAX_OUTPUT_BYTES + 2 * 1024, "{}", out.content.len());
        let shown = out.content.lines().count() - 1;
        assert!(shown > 200 && shown < 2000, "{shown}");
        let note = format!("... [showing lines 1-{shown} of 2000; use offset={} to continue]\n", shown + 1);
        assert!(out.content.ends_with(&note), "{}", &out.content[out.content.len() - 100..]);
        let out = read_tool().run(json!({"path": path(&f), "offset": shown + 1, "limit": 1})).await;
        assert!(out.content.starts_with(&format!("{:>6}\ty", shown + 1)), "paging goes on from there");
    }

    #[tokio::test]
    async fn reads_across_chunks() {
        // A line longer than a read chunk, CRLF endings, no final newline.
        let long = "x".repeat(200_000);
        let mut content = format!("{long}\r\nshort\r\n");
        for i in 3..=100_000 {
            content.push_str(&format!("line {i}\n"));
        }
        content.push_str("tail");
        let f = file_with(content.as_bytes());

        let out = read_tool().run(json!({"path": path(&f), "limit": 2})).await;
        let first = format!("     1\t{}... [line truncated]\n     2\tshort\n", "x".repeat(MAX_LINE_CHARS));
        assert_eq!(out.content, format!("{first}... [showing lines 1-2 of 100001; use offset=3 to continue]\n"));

        let out = read_tool().run(json!({"path": path(&f), "offset": 99_999})).await;
        assert_eq!(out.content, " 99999\tline 99999\n100000\tline 100000\n100001\ttail\n");
    }

    #[tokio::test]
    async fn empty_file() {
        let f = file_with(b"");
        let out = read_tool().run(json!({"path": path(&f)})).await;
        assert_eq!(out.content, format!("({} is empty)", path(&f)));
    }

    #[tokio::test]
    async fn offset_past_end_is_error() {
        let f = file_with(b"a\n");
        let out = read_tool().run(json!({"path": path(&f), "offset": 5})).await;
        assert!(out.is_error);
    }

    #[tokio::test]
    async fn rejects_binary() {
        let f = file_with(b"\x00\x01\x02");
        let out = read_tool().run(json!({"path": path(&f)})).await;
        assert!(out.is_error);
        assert!(out.content.contains("binary"));
    }

    #[tokio::test]
    async fn missing_file_is_error() {
        let out = read_tool().run(json!({"path": "/definitely/not/here"})).await;
        assert!(out.is_error);
    }

    #[tokio::test]
    async fn extracts_office_documents_with_line_numbers() {
        use std::io::Cursor;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("word/document.xml", options).unwrap();
        zip.write_all(
            br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
                <w:p><w:r><w:t>Summary</w:t></w:r></w:p>
                <w:p><w:r><w:t>Second line</w:t></w:r></w:p>
                <w:p><w:r><w:t>Third line</w:t></w:r></w:p>
            </w:body></w:document>"#,
        )
        .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let mut f = tempfile::Builder::new().suffix(".docx").tempfile().unwrap();
        f.write_all(&bytes).unwrap();
        let path = f.path().to_str().unwrap().to_string();

        let out = read_tool().run(json!({"path": path})).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.starts_with("     1\tSummary\n     2\tSecond line\n     3\tThird line\n"), "{}", out.content);

        let out = read_tool().run(json!({"path": path, "offset": 2, "limit": 1})).await;
        assert!(out.content.starts_with("     2\tSecond line\n"), "{}", out.content);
        assert!(out.content.contains("use offset=3 to continue"), "{}", out.content);
    }

    #[tokio::test]
    async fn pdf_fallback_extracts_text_for_text_only_models() {
        if crate::tools::office::extract_pdf_text(std::path::Path::new("/nonexistent")).is_err()
            && !std::path::Path::new("/opt/homebrew/bin/pdftotext").exists()
            && !std::path::Path::new("/usr/bin/pdftotext").exists()
        {
            return; // Poppler is not installed on this machine.
        }
        // Minimal one-page PDF with text "Hello Office" in Helvetica.
        let pdf = "%PDF-1.4\n\
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 144]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>endobj\n\
4 0 obj<</Length 44>>stream\nBT /F1 18 Tf 20 80 Td (Hello Office) Tj ET\nendstream endobj\n\
5 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\n\
trailer<</Root 1 0 R>>\n%%EOF\n";
        let mut f = tempfile::Builder::new().suffix(".pdf").tempfile().unwrap();
        f.write_all(pdf.as_bytes()).unwrap();
        let path = f.path().to_str().unwrap().to_string();
        let tool = ReadTool::new_with(FileTracker::default(), false);
        let out = tool.run(json!({"path": path})).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("Hello Office"), "{}", out.content);
        // Multimodal models still get the PDF block instead of text.
        let out = read_tool().run(json!({"path": path})).await;
        assert!(!out.is_error);
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.images[0]["type"], "document");
    }
}
