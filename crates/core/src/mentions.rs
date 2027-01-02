//! `@file` mentions in user input.
//!
//! `@path` attaches a file (or directory listing) to the prompt so the model
//! sees it without spending a tool call:
//!
//! - `@src/main.rs`           the whole file, line-numbered (first 2000 lines)
//! - `@src/main.rs#L10-20`    lines 10 to 20 (`#L10` for a single line)
//! - `@src/`                  a listing of the directory
//! - `@shot.png` / `@doc.pdf` sent as an image / PDF document block
//! - `@"path with spaces.txt"`
//!
//! A mention only counts when the path exists and the `@` does not follow
//! an e-mail-address character, so `me@example.com` and `@username` are left
//! alone. Trailing punctuation or Chinese text after the path is ignored
//! (`@main.rs,` / `看看@main.rs的代码`).
//!
//! Images pasted into the REPL are attachments too, shown in the prompt as
//! `[Image #n]`.

use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use crate::llm::Message;
use crate::tools::workdir;
use crate::tools::{FileTracker, number_lines};

const MAX_TEXT_LINES: usize = 2000;
const MAX_TEXT_BYTES: u64 = 1024 * 1024;
/// The API takes images up to 5 MB in base64; one budget for uploads and previews.
pub use crate::tools::media::MAX_IMAGE_BYTES;
pub(crate) const MAX_PDF_BYTES: u64 = 20 * 1024 * 1024;
const MAX_DIR_ENTRIES: usize = 500;
const TRAILING_PUNCTUATION: &[char] = &[
    ',', '.', ';', ':', '!', '?', ')', ']', '}', '"', '\'', '，', '。', '；', '：', '！', '？',
    '）',
];

/// One resolved mention, ready to go into the user message.
#[derive(Debug)]
pub struct Attachment {
    /// Short description for the terminal, e.g. `src/main.rs (120 lines)`.
    pub label: String,
    pub blocks: Vec<Value>,
}

#[derive(Debug, Default)]
pub struct Expanded {
    pub attachments: Vec<Attachment>,
    /// Mentions of existing paths that could not be attached.
    pub warnings: Vec<String>,
}

impl Expanded {
    /// User message content: attachments first, then the prompt, which is
    /// the recommended order for long documents.
    pub fn into_content(self, prompt: &str) -> Vec<Value> {
        let mut content: Vec<Value> = self
            .attachments
            .into_iter()
            .flat_map(|a| a.blocks)
            .collect();
        content.push(json!({"type": "text", "text": prompt}));
        content
    }
}

/// Finds and resolves every `@` mention in `input`. Text files attached this
/// way are recorded in `files`, so the model may overwrite them.
pub fn expand(input: &str, files: &FileTracker) -> Expanded {
    let mut expanded = Expanded::default();
    let mut seen = Vec::new();
    for token in tokens(input) {
        let Some(mention) = resolve(&token) else {
            continue;
        };
        if seen.contains(&mention) {
            continue;
        }
        match attach(&mention, files) {
            Ok(a) => expanded.attachments.push(a),
            Err(e) => expanded.warnings.push(format!("@{}: {e}", mention.path)),
        }
        seen.push(mention);
    }
    expanded
}

#[derive(Debug, Clone, PartialEq)]
struct Mention {
    path: String,
    /// 1-based inclusive line range.
    lines: Option<(usize, usize)>,
}

/// Raw mention texts (without the `@`), in order of appearance.
///
/// An `@` starts a mention unless it follows a character that can appear in
/// an e-mail address, so `看看@a.rs` works but `me@example.com` is skipped.
fn tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(offset) = input[pos..].find('@') {
        let at = pos + offset;
        pos = at + 1;
        let prev = input[..at].chars().next_back();
        if prev.is_some_and(|c| c.is_ascii_alphanumeric() || "._-+%".contains(c)) {
            continue;
        }
        let rest = &input[at + 1..];
        let (token, consumed) = match rest.strip_prefix('"') {
            Some(quoted) => match quoted.find('"') {
                Some(end) => (&quoted[..end], end + 2),
                None => continue,
            },
            None => {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                (&rest[..end], end)
            }
        };
        if !token.is_empty() {
            out.push(token.to_string());
        }
        pos += consumed;
    }
    out
}

/// Turns a token into a mention of an existing path. Besides the whole
/// token, it tries dropping a trailing run of punctuation or non-ASCII text
/// (`@a.rs，谢谢`, `@a.rs的代码`), longest candidate first.
fn resolve(token: &str) -> Option<Mention> {
    let mut cuts = vec![token.len()];
    for (i, c) in token.char_indices().rev() {
        if c.is_ascii() && !TRAILING_PUNCTUATION.contains(&c) {
            break;
        }
        if i > 0 {
            cuts.push(i);
        }
    }
    cuts.into_iter()
        .filter_map(|cut| parse_mention(&token[..cut]))
        .find_map(|m| {
            let path = workdir::resolve(&m.path);
            Path::new(&path).exists().then_some(Mention {
                path,
                lines: m.lines,
            })
        })
}

/// Splits an optional `#L<start>[-<end>]` suffix off a path.
fn parse_mention(token: &str) -> Option<Mention> {
    let Some((path, range)) = token.rsplit_once("#L") else {
        return Some(Mention {
            path: token.to_string(),
            lines: None,
        });
    };
    let (start, end) = match range.split_once('-') {
        Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
        None => {
            let n = range.parse().ok()?;
            (n, n)
        }
    };
    if start == 0 || end < start {
        return None;
    }
    Some(Mention {
        path: path.to_string(),
        lines: Some((start, end)),
    })
}

/// Only references from the skill's source are expanded. Arguments and
/// command output never introduce additional file reads.
pub(crate) async fn skill_references(
    input: &str,
    dir: &Path,
    files: &FileTracker,
) -> Result<String, String> {
    let mut out = String::new();
    let mut seen = Vec::new();
    for name in tokens(input) {
        let relative = dir.join(&name);
        let Some(mention) = resolve(&relative.to_string_lossy()).or_else(|| resolve(&name)) else {
            continue;
        };
        if seen.contains(&mention) {
            continue;
        }
        let path = Path::new(&mention.path);
        if let Some(sandbox) = crate::security::sandbox::active() {
            sandbox.check_read(path)?;
        }
        crate::security::permissions::nested("read", &json!({"path":mention.path})).await?;
        let attachment = attach(&mention, files)?;
        for block in attachment.blocks {
            if let Some(text) = block["text"].as_str() {
                out.push_str("\n\n");
                out.push_str(text);
            }
        }
        seen.push(mention);
        if out.len() >= MAX_TEXT_BYTES as usize {
            break;
        }
    }
    Ok(out)
}

fn attach(mention: &Mention, files: &FileTracker) -> Result<Attachment, String> {
    let path = Path::new(&mention.path);
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.is_dir() {
        return attach_dir(&mention.path);
    }
    if let Some(media) = media_block(path, &mention.path, meta.len()) {
        let (label, block) = media?;
        let mut blocks = Vec::new();
        if block["type"] == "image" {
            blocks.push(json!({"type": "text", "text": format!("Image @{}:", mention.path)}));
        }
        blocks.push(block);
        return Ok(Attachment { label, blocks });
    }
    if let Some(kind) = crate::tools::office::kind_for(path) {
        // Extracted text never grants permission to overwrite the binary original.
        let text = crate::tools::office::extract(path)?;
        return text_attachment(mention, &text, Some(kind)).map(|(attachment, _)| attachment);
    }
    let bytes = read_capped(path, meta.len(), MAX_TEXT_BYTES)?;
    if bytes.contains(&0) {
        return Err("binary file, not attached".into());
    }
    let (attachment, whole) = text_attachment(mention, &String::from_utf8_lossy(&bytes), None)?;
    if whole {
        files.record(path);
    } else if let Some((start, end)) = mention.lines {
        files.record_excerpt(
            path,
            start,
            end,
            String::from_utf8_lossy(&bytes).lines().count(),
        );
    } else {
        files.record_partial(path);
    }
    Ok(attachment)
}

/// An image (png, jpg, gif, webp) or PDF file as a content block, with a
/// label such as `shot.png (image, 120 KB)`; `None` for other files. `name`
/// is how the file is referred to, and `size` its length.
pub fn media_block(path: &Path, name: &str, size: u64) -> Option<Result<(String, Value), String>> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let media_type = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        _ => return None,
    };
    let limit = if ext == "pdf" {
        MAX_PDF_BYTES
    } else {
        MAX_IMAGE_BYTES
    };
    let bytes = match read_capped(path, size, limit) {
        Ok(bytes) => bytes,
        Err(e) => return Some(Err(e)),
    };
    Some(Ok(match ext.as_str() {
        "pdf" => (
            format!("{name} (PDF, {})", human_size(size)),
            json!({
                "type": "document",
                "title": name,
                "source": {"type": "base64", "media_type": media_type, "data": BASE64.encode(bytes)},
            }),
        ),
        _ => (
            format!("{name} (image, {})", human_size(size)),
            image_block(media_type, &bytes),
        ),
    }))
}

fn image_block(media_type: &str, bytes: &[u8]) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": BASE64.encode(bytes)}})
}

/// What stands for pasted image `n` in the prompt.
pub fn image_placeholder(n: usize) -> String {
    format!("[Image #{n}]")
}

/// Pasted image `n`, introduced by its placeholder.
pub fn pasted_image(n: usize, media_type: &str, bytes: &[u8]) -> Attachment {
    let name = image_placeholder(n);
    Attachment {
        label: format!("{name} (image, {})", human_size(bytes.len() as u64)),
        blocks: vec![
            json!({"type": "text", "text": format!("{name}:")}),
            image_block(media_type, bytes),
        ],
    }
}

/// The highest pasted image number in a conversation, so the next one gets
/// a number of its own; 0 if it has none.
pub fn last_pasted_image(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|m| m.role == "user")
        .flat_map(|m| &m.content)
        .filter_map(|b| {
            b["text"]
                .as_str()?
                .strip_prefix("[Image #")?
                .strip_suffix("]:")?
                .parse()
                .ok()
        })
        .max()
        .unwrap_or(0)
}

fn text_attachment(
    mention: &Mention,
    text: &str,
    office: Option<crate::tools::office::Kind>,
) -> Result<(Attachment, bool), String> {
    let total = text.lines().count();
    let prefix = office
        .map(|kind| format!("{}, ", kind.label()))
        .unwrap_or_default();
    let (body, detail, attr, whole) = match mention.lines {
        Some((start, end)) => {
            let body = number_lines(text, start, end - start + 1)?;
            let end = end.min(total);
            (
                body,
                format!("lines {start}-{end}"),
                format!(" lines=\"{start}-{end}\""),
                start == 1 && end == total,
            )
        }
        None if text.is_empty() || (office.is_some() && text.trim().is_empty()) => {
            let empty = if office.is_some() {
                "(no extractable text)\n"
            } else {
                "(empty file)\n"
            };
            (empty.into(), "empty".into(), String::new(), true)
        }
        None => (
            number_lines(text, 1, MAX_TEXT_LINES)?,
            format!("{total} lines"),
            String::new(),
            total <= MAX_TEXT_LINES,
        ),
    };
    let attachment = Attachment {
        label: format!("{} ({prefix}{detail})", mention.path),
        blocks: vec![json!({
            "type": "text",
            "text": format!("<file path=\"{}\"{attr}>\n{body}</file>", mention.path),
        })],
    };
    Ok((attachment, whole))
}

/// A text file as an attachment block, as `@path` attaches it but cut to
/// `max_bytes` (on a line boundary, saying so), using recently accessed ranges. Only a complete copy counts as a whole read.
/// `None` for a file that is gone, binary or empty.
pub fn reattach(path: &Path, max_bytes: usize, files: &FileTracker) -> Option<Value> {
    let meta = std::fs::metadata(path)
        .ok()
        .filter(|m| m.is_file() && m.len() > 0)?;
    let bytes = read_capped(path, meta.len(), MAX_TEXT_BYTES)
        .ok()
        .filter(|b| !b.contains(&0))?;
    let text = String::from_utf8_lossy(&bytes);
    let total = text.lines().count();
    let mut ranges = files.focus_ranges(path, &bytes);
    if ranges.is_empty() {
        ranges.push((1, total));
    }
    let cwd = workdir::get();
    let name = path.strip_prefix(&cwd).unwrap_or(path).display();
    let mut selected = std::collections::BTreeMap::new();
    let mut remaining = max_bytes;
    for (first, last) in ranges {
        if remaining == 0 || first > last {
            break;
        }
        let numbered = number_lines(&text, first, (last - first + 1).min(MAX_TEXT_LINES)).ok()?;
        for (n, line) in (first..=last).zip(numbered.lines()) {
            if line.starts_with("...") || line.len() + 1 > remaining {
                break;
            }
            if let std::collections::btree_map::Entry::Vacant(entry) = selected.entry(n) {
                remaining -= line.len() + 1;
                entry.insert(line.to_owned());
            }
        }
    }

    let mut spans = Vec::new();
    let mut body = String::new();
    let mut last = 0;
    let mut start = 0;
    for (n, line) in selected {
        if last == 0 || n != last + 1 {
            if last != 0 {
                spans.push(format!("{start}-{last}"));
                body.push_str("...\n");
            }
            start = n;
        }
        last = n;
        body.push_str(&line);
        body.push('\n');
    }
    if last > 0 {
        spans.push(format!("{start}-{last}"));
    }
    let attr = if spans.len() == 1 && start == 1 && last == total {
        files.record(path);
        String::new()
    } else {
        body.push_str(&format!(
            "... ({total} lines in all; read the rest if you need it)\n"
        ));
        format!(" lines=\"{}\" total=\"{total}\"", spans.join(","))
    };
    Some(json!({"type":"text","text":format!("<file path=\"{name}\"{attr}>\n{body}</file>")}))
}

fn attach_dir(dir: &str) -> Result<Attachment, String> {
    let mut entries: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect();
    entries.sort();
    let total = entries.len();
    let mut body = entries
        .into_iter()
        .take(MAX_DIR_ENTRIES)
        .collect::<Vec<_>>()
        .join("\n");
    if total > MAX_DIR_ENTRIES {
        body.push_str(&format!("\n... [{} more entries]", total - MAX_DIR_ENTRIES));
    }
    Ok(Attachment {
        label: format!("{dir} (directory, {total} entries)"),
        blocks: vec![
            json!({"type": "text", "text": format!("<directory path=\"{dir}\">\n{body}\n</directory>")}),
        ],
    })
}

fn read_capped(path: &Path, size: u64, max: u64) -> Result<Vec<u8>, String> {
    if size > max {
        return Err(format!(
            "{} is larger than the {} limit",
            human_size(size),
            human_size(max)
        ));
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

pub fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
        b if b >= 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{b} B"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::FileTracker;

    #[test]
    fn truncated_reattach_keeps_whole_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("writable.txt");
        let text: String = (0..200)
            .map(|i| format!("line {i} {}\n", "x".repeat(20)))
            .collect();
        std::fs::write(&path, &text).unwrap();
        let files = FileTracker::default();
        files.record(&path);
        assert!(files.check_writable_whole(&path).is_ok());

        // Reattaching with a tiny byte cap cuts the copy but must not downgrade
        // the file from whole to partial in the tracker.
        let block = reattach(&path, 200, &files).expect("reattached block");
        let rendered = block["text"].as_str().unwrap();
        assert!(rendered.contains("lines=\"1-"), "{rendered}");
        assert!(
            rendered.contains("read the rest if you need it"),
            "{rendered}"
        );
        assert_eq!(files.check_writable_whole(&path), Ok(()));
    }

    #[test]
    fn truncated_reattach_handles_multibyte_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cn.md");
        std::fs::write(&path, "中文内容测试\n".repeat(100)).unwrap();
        let files = FileTracker::default();
        // Any byte cap, including those landing inside a 3-byte character,
        // must cut on a char boundary instead of panicking.
        for cap in 8..80 {
            let block = reattach(&path, cap, &files).expect("reattached block");
            let rendered = block["text"].as_str().unwrap();
            assert!(rendered.starts_with("<file"), "cap {cap}: {rendered}");
        }
    }

    #[test]
    fn full_reattach_still_records_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("small.txt");
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let files = FileTracker::default();
        let _ = reattach(&path, 10_000, &files).expect("reattached block");
        assert_eq!(files.check_writable_whole(&path), Ok(()));
    }
}
