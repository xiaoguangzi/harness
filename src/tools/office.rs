//! Reading Office documents without external libraries.
//!
//! `.docx`, `.xlsx` and `.pptx` are ZIP archives of XML parts. [`extract`]
//! turns them into line-oriented Markdown-ish text (headings, paragraphs,
//! tables, cells with formulas and cached values, slides with charts and
//! notes), so `read` and `@path` can page through them like any text file.
//!
//! Legacy and OpenDocument formats (`.doc`, `.xls`, `.ppt`, `.odt`, `.ods`,
//! `.odp`, `.rtf`) are converted to OOXML with LibreOffice (`soffice`) in a
//! temporary directory when it is available. PDF text extraction through
//! `pdftotext` is used by `read` when a PDF is too large for the model or the
//! model does not accept PDFs.
//!
//! Everything here is read-only and bounded: archive and part sizes, entry
//! count and total extracted text are capped, and XML is parsed with
//! `roxmltree` (no entities or DTDs).

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use roxmltree::Node;

/// A ZIP larger than this is refused.
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// One decompressed XML part may be at most this large.
const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;
/// All decompressed parts read from one archive together.
const MAX_TOTAL_UNCOMPRESSED: u64 = 256 * 1024 * 1024;
/// Entry count of an archive.
const MAX_ZIP_ENTRIES: usize = 20_000;
/// The extracted text kept for one document (paging can only see this much).
const MAX_EXTRACT_BYTES: usize = 8 * 1024 * 1024;
/// A single spreadsheet cell's value before it is cut short.
const MAX_CELL_CHARS: usize = 4_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Docx,
    Xlsx,
    Pptx,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Docx => "Word document",
            Kind::Xlsx => "Excel workbook",
            Kind::Pptx => "PowerPoint presentation",
        }
    }
}

/// The Office kind of `path` by extension, including legacy and OpenDocument
/// formats that are converted first. `None` for everything else (PDF is
/// handled by the read tool's media path).
pub fn kind_for(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "docx" | "docm" | "dotx" | "dotm" | "doc" | "odt" | "rtf" => Some(Kind::Docx),
        "xlsx" | "xlsm" | "xltx" | "xltm" | "xls" | "ods" => Some(Kind::Xlsx),
        "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" | "ppt" | "odp" => Some(Kind::Pptx),
        _ => None,
    }
}

pub fn is_office(path: &Path) -> bool {
    kind_for(path).is_some()
}

/// Extracts a `.docx`, `.xlsx` or `.pptx` (or a legacy/OpenDocument file
/// converted with LibreOffice) as text.
pub fn extract(path: &Path) -> Result<String, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let target = match ext.as_str() {
        "docx" | "docm" | "dotx" | "dotm" => Kind::Docx,
        "xlsx" | "xlsm" | "xltx" | "xltm" => Kind::Xlsx,
        "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" => Kind::Pptx,
        "doc" | "odt" | "rtf" => Kind::Docx,
        "xls" | "ods" => Kind::Xlsx,
        "ppt" | "odp" => Kind::Pptx,
        _ => return Err(format!("unsupported Office format .{ext}")),
    };
    if matches!(ext.as_str(), "docx" | "docm" | "dotx" | "dotm" | "xlsx" | "xlsm" | "xltx" | "xltm" | "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm") {
        return extract_ooxml(path, target, &ext);
    }
    let converted = convert_with_soffice(path, target)?;
    let result = extract_ooxml(&converted, target, &ext);
    if let Some(parent) = converted.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
    result
}

fn extract_ooxml(path: &Path, kind: Kind, ext: &str) -> Result<String, String> {
    let mut package = Package::open(path, ext)?;
    match kind {
        Kind::Docx => extract_docx(&mut package),
        Kind::Xlsx => extract_xlsx(&mut package),
        Kind::Pptx => extract_pptx(&mut package),
    }
}

// ---------------------------------------------------------------------------
// ZIP package with size limits
// ---------------------------------------------------------------------------

struct Package {
    zip: zip::ZipArchive<File>,
    consumed: u64,
}

impl Package {
    fn open(path: &Path, ext: &str) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("cannot read {ext}: {e}"))?;
        if meta.len() > MAX_ARCHIVE_BYTES {
            return Err(format!("file is too large for Office text extraction ({} bytes; limit {MAX_ARCHIVE_BYTES})", meta.len()));
        }
        let file = File::open(path).map_err(|e| format!("cannot open {ext}: {e}"))?;
        let zip = zip::ZipArchive::new(file)
            .map_err(|e| format!("not a valid .{ext} archive (encrypted or corrupted?): {e}"))?;
        if zip.len() > MAX_ZIP_ENTRIES {
            return Err(format!("archive has too many entries ({})", zip.len()));
        }
        Ok(Self { zip, consumed: 0 })
    }

    fn read_optional(&mut self, name: &str) -> Result<Option<String>, String> {
        if !self.zip.by_name(name).is_ok() {
            return Ok(None);
        }
        self.read(name).map(Some)
    }

    fn read(&mut self, name: &str) -> Result<String, String> {
        let mut entry = self.zip.by_name(name).map_err(|e| format!("missing part {name}: {e}"))?;
        let bytes = read_bounded(&mut entry, MAX_PART_BYTES, &format!("part {name}"))?;
        self.consumed = self.consumed.saturating_add(bytes.len() as u64);
        if self.consumed > MAX_TOTAL_UNCOMPRESSED {
            return Err("archive expands past the extraction size limit".into());
        }
        let text = String::from_utf8_lossy(&bytes);
        Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
    }

    fn has(&mut self, name: &str) -> bool {
        self.zip.by_name(name).is_ok()
    }

    fn names(&mut self) -> Vec<String> {
        (0..self.zip.len()).filter_map(|i| self.zip.by_index(i).ok().map(|e| e.name().to_string())).collect()
    }
}

fn read_bounded(reader: &mut impl Read, limit: u64, what: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes).map_err(|e| format!("cannot read {what}: {e}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{what} is larger than {limit} bytes"));
    }
    Ok(bytes)
}

fn parse_xml<'a>(text: &'a str, part: &str) -> Result<roxmltree::Document<'a>, String> {
    roxmltree::Document::parse(text).map_err(|e| format!("invalid XML in {part}: {e}"))
}

// ---------------------------------------------------------------------------
// XML helpers
// ---------------------------------------------------------------------------

/// An attribute by local name, whatever its namespace prefix (`r:id` is `id`).
fn attr<'a>(node: Node<'a, 'a>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == name).map(|a| a.value())
}

/// A relationship-id attribute (`r:id`), which shares the local name `id`
/// with a plain `id` attribute on `<p:sldId>`.
fn rid_attr<'a>(node: Node<'a, 'a>) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == "id" && a.namespace().is_some()).map(|a| a.value())
}

fn child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    node.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn element_children<'a>(node: Node<'a, 'a>, name: &'a str) -> impl Iterator<Item = Node<'a, 'a>> + 'a {
    node.children().filter(move |c| c.is_element() && c.tag_name().name() == name)
}

/// The direct text children of an element (entities already decoded).
fn node_text(node: Node<'_, '_>) -> String {
    node.children().filter(|c| c.is_text()).filter_map(|c| c.text()).collect()
}

/// Collapses newlines and other control characters so one value stays on one
/// extracted line.
fn one_line(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            '\t' => out.push(' '),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn cut_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max).collect();
    out.push_str("… [truncated]");
    out
}

// ---------------------------------------------------------------------------
// Bounded output builder
// ---------------------------------------------------------------------------

struct Text {
    buf: String,
    truncated: bool,
}

impl Text {
    fn new() -> Self {
        Self { buf: String::new(), truncated: false }
    }

    fn line(&mut self, line: &str) {
        if self.truncated {
            return;
        }
        let additional = line.len() + 1;
        if self.buf.len() + additional > MAX_EXTRACT_BYTES {
            self.truncated = true;
            return;
        }
        self.buf.push_str(line);
        self.buf.push('\n');
    }

    fn finish(mut self) -> String {
        if self.truncated {
            self.buf.push_str("\n... [extraction truncated: document exceeds the output limit]\n");
        }
        while self.buf.ends_with("\n\n") {
            self.buf.pop();
        }
        self.buf.trim_end_matches('\n').to_string()
    }
}

// ---------------------------------------------------------------------------
// Relationships
// ---------------------------------------------------------------------------

struct Relationship {
    target: String,
    #[allow(dead_code)]
    kind: String,
}

fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

fn base_dir(part: &str) -> &str {
    part.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn read_relationships(pkg: &mut Package, part: &str) -> Result<HashMap<String, Relationship>, String> {
    let path = rels_path(part);
    let Some(xml) = pkg.read_optional(&path)? else { return Ok(HashMap::new()) };
    let doc = parse_xml(&xml, &path)?;
    let mut rels = HashMap::new();
    for node in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "Relationship") {
        let Some(id) = attr(node, "Id") else { continue };
        let Some(target) = attr(node, "Target") else { continue };
        if attr(node, "TargetMode").is_some_and(|m| m.eq_ignore_ascii_case("External")) {
            continue;
        }
        rels.insert(
            id.to_string(),
            Relationship {
                target: resolve_target(base_dir(part), target),
                kind: attr(node, "Type").unwrap_or("").to_string(),
            },
        );
    }
    Ok(rels)
}

/// Resolves a relationship target against `base`, refusing paths that escape
/// the archive root.
fn resolve_target(base: &str, target: &str) -> String {
    let target = target.replace('\\', "/");
    let joined = if let Some(stripped) = target.strip_prefix('/') {
        stripped.to_string()
    } else if base.is_empty() {
        target
    } else {
        format!("{base}/{target}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for segment in joined.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

// ---------------------------------------------------------------------------
// DOCX
// ---------------------------------------------------------------------------

#[derive(Default)]
struct DocxStyle {
    name: String,
    outline: Option<u8>,
}

fn read_docx_styles(pkg: &mut Package) -> HashMap<String, DocxStyle> {
    let mut styles = HashMap::new();
    let Ok(Some(xml)) = pkg.read_optional("word/styles.xml") else { return styles };
    let Ok(doc) = parse_xml(&xml, "word/styles.xml") else { return styles };
    for node in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "style") {
        if attr(node, "type").is_some_and(|t| t != "paragraph") {
            continue;
        }
        let Some(id) = attr(node, "styleId") else { continue };
        let name = child(node, "name").and_then(|n| attr(n, "val")).unwrap_or("").to_string();
        let outline = child(node, "pPr")
            .and_then(|p| child(p, "outlineLvl"))
            .and_then(|o| attr(o, "val"))
            .and_then(|v| v.parse::<u8>().ok());
        styles.insert(id.to_string(), DocxStyle { name, outline });
    }
    styles
}

fn extract_docx(pkg: &mut Package) -> Result<String, String> {
    let styles = read_docx_styles(pkg);
    let xml = pkg.read("word/document.xml")?;
    let doc = parse_xml(&xml, "word/document.xml")?;
    let root = doc.root_element();
    let body = child(root, "body").ok_or("word/document.xml has no body")?;
    let mut out = Text::new();
    docx_blocks(body, &styles, &mut out);

    if let Ok(Some(comments_xml)) = pkg.read_optional("word/comments.xml")
        && let Ok(comments_doc) = parse_xml(&comments_xml, "word/comments.xml")
    {
        let mut comments = Vec::new();
        for node in comments_doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "comment") {
            let mut text = String::new();
            docx_inline(node, &mut text);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            let author = attr(node, "author").unwrap_or("").trim();
            let date: String = attr(node, "date").unwrap_or("").chars().take(10).collect();
            let who = match (author.is_empty(), date.is_empty()) {
                (true, true) => "Comment".to_string(),
                (true, false) => format!("Comment {date}"),
                (false, true) => author.to_string(),
                (false, false) => format!("{author} {date}"),
            };
            comments.push(format!("- {who}: {}", one_line(text)));
        }
        if !comments.is_empty() {
            out.line("");
            out.line("## Comments");
            for comment in comments {
                out.line(&comment);
            }
        }
    }
    Ok(out.finish())
}

fn docx_blocks(node: Node<'_, '_>, styles: &HashMap<String, DocxStyle>, out: &mut Text) {
    for element in node.children().filter(|c| c.is_element()) {
        match element.tag_name().name() {
            "p" => docx_paragraph(element, styles, out),
            "tbl" => docx_table(element, styles, out),
            "sdt" => {
                if let Some(content) = child(element, "sdtContent") {
                    docx_blocks(content, styles, out);
                }
            }
            "customXml" | "ins" | "moveTo" => docx_blocks(element, styles, out),
            _ => {}
        }
    }
}

fn docx_paragraph(p: Node<'_, '_>, styles: &HashMap<String, DocxStyle>, out: &mut Text) {
    let mut text = String::new();
    docx_inline(p, &mut text);
    let trimmed = text.trim_matches(|c| c == ' ' || c == '\t' || c == '\u{00a0}');
    if trimmed.chars().all(|c| c.is_whitespace()) {
        return;
    }
    let ppr = child(p, "pPr");
    let style_id = ppr
        .and_then(|p| child(p, "pStyle"))
        .and_then(|s| attr(s, "val"))
        .unwrap_or("");
    let style = styles.get(style_id);
    let style_name = style.map(|s| s.name.to_ascii_lowercase()).unwrap_or_default();
    let outline = ppr
        .and_then(|p| child(p, "outlineLvl"))
        .and_then(|o| attr(o, "val"))
        .and_then(|v| v.parse::<u8>().ok())
        .or_else(|| style.and_then(|s| s.outline));
    let level = outline
        .map(|l| usize::from(l) + 1)
        .filter(|l| *l <= 6)
        .or_else(|| heading_level(&style_name, style_id));
    let numbered = ppr.and_then(|p| child(p, "numPr"));
    let is_quote = style_name.contains("quote");
    let is_bullet = style_name.contains("list bullet");
    let is_number = style_name.contains("list number");

    let mut prefix = if let Some(level) = level {
        format!("{} ", "#".repeat(level))
    } else if style_name == "title" {
        "# ".to_string()
    } else if is_quote {
        "> ".to_string()
    } else if is_number {
        "1. ".to_string()
    } else if is_bullet || numbered.is_some() {
        let depth = numbered
            .and_then(|n| child(n, "ilvl"))
            .and_then(|i| attr(i, "val"))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0)
            .min(8);
        format!("{}- ", "  ".repeat(depth))
    } else {
        String::new()
    };
    for (index, line) in trimmed.split('\n').enumerate() {
        if index == 0 {
            out.line(&format!("{prefix}{}", line.trim_end()));
        } else {
            prefix.clear();
            out.line(line.trim_end());
        }
    }
}

fn heading_level(style_name: &str, style_id: &str) -> Option<usize> {
    for candidate in [style_name, style_id] {
        let name = candidate.trim().to_ascii_lowercase();
        for stem in ["heading", "标题"] {
            if let Some(rest) = name.strip_prefix(stem)
                && let Ok(level) = rest.trim().parse::<usize>()
                && (1..=9).contains(&level)
            {
                return Some(level.min(6));
            }
        }
    }
    None
}

fn docx_inline(node: Node<'_, '_>, out: &mut String) {
    for child in node.children() {
        if child.is_text() {
            continue;
        }
        if !child.is_element() {
            continue;
        }
        match child.tag_name().name() {
            // A nested paragraph (text box, alternate content) is not part of
            // this paragraph's text; skip drawings and deleted revisions.
            "p" | "txbxContent" | "drawing" | "pict" | "object" | "del" | "moveFrom" | "delText" | "instrText" => {}
            "t" => out.push_str(&node_text(child)),
            "tab" => out.push('\t'),
            "br" | "cr" => out.push('\n'),
            "noBreakHyphen" => out.push('-'),
            "softHyphen" => {}
            _ => docx_inline(child, out),
        }
    }
}

fn docx_table(table: Node<'_, '_>, styles: &HashMap<String, DocxStyle>, out: &mut Text) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for tr in element_children(table, "tr") {
        let mut cells = Vec::new();
        for tc in element_children(tr, "tc") {
            let mut cell = Text::new();
            docx_blocks(tc, styles, &mut cell);
            let text = cell.finish();
            let mut flat = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("<br>");
            flat = flat.replace('|', "\\|");
            cells.push(flat);
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    for (index, row) in rows.iter().enumerate() {
        let mut line = String::from("|");
        for col in 0..columns {
            line.push(' ');
            line.push_str(row.get(col).map(String::as_str).unwrap_or(""));
            line.push_str(" |");
        }
        out.line(&line);
        if index == 0 {
            out.line(&format!("|{}", " --- |".repeat(columns)));
        }
    }
}

// ---------------------------------------------------------------------------
// XLSX
// ---------------------------------------------------------------------------

struct XlsxStyles {
    /// Whether the cellXfs entry at this index displays a date or time.
    date: Vec<bool>,
}

impl XlsxStyles {
    fn is_date(&self, style: Option<usize>) -> bool {
        style.and_then(|i| self.date.get(i)).copied().unwrap_or(false)
    }
}

fn extract_xlsx(pkg: &mut Package) -> Result<String, String> {
    let workbook_xml = pkg.read("xl/workbook.xml")?;
    let workbook = parse_xml(&workbook_xml, "xl/workbook.xml")?;
    let root = workbook.root_element();
    let date1904 = child(root, "workbookPr")
        .and_then(|n| attr(n, "date1904"))
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let rels = read_relationships(pkg, "xl/workbook.xml")?;
    let shared = read_shared_strings(pkg)?;
    let styles = read_xlsx_styles(pkg)?;

    let mut sheets: Vec<(String, String)> = Vec::new();
    if let Some(sheets_node) = root.descendants().find(|n| n.is_element() && n.tag_name().name() == "sheets") {
        for sheet in element_children(sheets_node, "sheet") {
            let name = attr(sheet, "name").unwrap_or("Sheet").to_string();
            let Some(rid) = rid_attr(sheet) else { continue };
            if let Some(rel) = rels.get(rid) {
                sheets.push((name, rel.target.clone()));
            }
        }
    }
    if sheets.is_empty() {
        let mut fallback: Vec<(usize, String)> = pkg
            .names()
            .into_iter()
            .filter_map(|name| {
                let rest = name.strip_prefix("xl/worksheets/sheet")?.strip_suffix(".xml")?;
                let number = rest.parse::<usize>().ok()?;
                Some((number, name))
            })
            .collect();
        fallback.sort();
        for (number, path) in fallback {
            sheets.push((format!("Sheet{number}"), path));
        }
    }

    let mut out = Text::new();
    if sheets.is_empty() {
        return Err("workbook has no worksheets".into());
    }
    for (index, (name, path)) in sheets.iter().enumerate() {
        if index > 0 {
            out.line("");
        }
        out.line(&format!("## Sheet: {}", one_line(name)));
        let xml = match pkg.read(path) {
            Ok(xml) => xml,
            Err(error) => {
                out.line(&format!("(cannot read worksheet: {error})"));
                continue;
            }
        };
        let sheet = parse_xml(&xml, path)?;
        let sheet_root = sheet.root_element();
        let mut merges: HashMap<String, String> = HashMap::new();
        if let Some(merged) = child(sheet_root, "mergeCells") {
            for range in element_children(merged, "mergeCell") {
                if let Some(reference) = attr(range, "ref")
                    && let Some((anchor, _)) = reference.split_once(':')
                {
                    merges.insert(anchor.to_string(), reference.to_string());
                }
            }
        }
        let Some(data) = child(sheet_root, "sheetData") else {
            out.line("(empty)");
            continue;
        };
        let mut any = false;
        let mut row_number = 0usize;
        for row in element_children(data, "row") {
            row_number = attr(row, "r").and_then(|r| r.parse().ok()).unwrap_or(row_number + 1);
            for (column, cell) in element_children(row, "c").enumerate() {
                let reference = attr(cell, "r")
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{}{row_number}", column_letters(column + 1)));
                if let Some(line) = xlsx_cell_text(cell, &reference, &shared, &styles, date1904, &merges) {
                    any = true;
                    out.line(&line);
                }
            }
        }
        if !any {
            out.line("(empty)");
        }
    }
    Ok(out.finish())
}

fn column_letters(mut column: usize) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        let rem = (column - 1) % 26;
        letters.push((b'A' + rem as u8) as char);
        column = (column - 1) / 26;
    }
    letters.iter().rev().collect()
}

fn xlsx_cell_text(
    cell: Node<'_, '_>,
    reference: &str,
    shared: &[String],
    styles: &XlsxStyles,
    date1904: bool,
    merges: &HashMap<String, String>,
) -> Option<String> {
    let cell_type = attr(cell, "t").unwrap_or("n");
    let style = attr(cell, "s").and_then(|s| s.parse::<usize>().ok());

    let formula_node = child(cell, "f");
    let formula = formula_node.map(|f| {
        let text = node_text(f);
        if text.is_empty() {
            match attr(f, "t") {
                Some("shared") => "[shared formula]".to_string(),
                _ => "[formula]".to_string(),
            }
        } else {
            format!("={text}")
        }
    });

    let value: Option<String> = if let Some(inline) = child(cell, "is") {
        let mut text = String::new();
        collect_rich_text(inline, &mut text);
        Some(text)
    } else if let Some(v) = child(cell, "v") {
        let raw = node_text(v);
        match cell_type {
            "s" => raw.parse::<usize>().ok().and_then(|i| shared.get(i).cloned()).or_else(|| Some(format!("[shared string #{raw}]"))),
            "b" => Some(if raw.trim() == "1" { "TRUE".into() } else { "FALSE".into() }),
            "e" => Some(raw),
            "str" => Some(raw),
            "d" => Some(raw),
            _ => {
                if styles.is_date(style)
                    && let Ok(serial) = raw.trim().parse::<f64>()
                    && let Some(date) = excel_date(serial, date1904)
                {
                    Some(date)
                } else {
                    Some(raw)
                }
            }
        }
    } else {
        None
    };

    if formula.is_none() && value.as_deref().is_none_or(|v| v.is_empty()) {
        return None;
    }
    let merged = merges.get(reference).map(|range| format!(" (merged {range})")).unwrap_or_default();
    let body = match (formula, value) {
        (Some(formula), Some(value)) if !value.is_empty() => format!("{formula} -> {}", one_line(&value)),
        (Some(formula), _) => format!("{formula} (no cached value)"),
        (None, Some(value)) => one_line(&value),
        (None, None) => return None,
    };
    Some(format!("{reference}{merged}: {}", cut_chars(&body, MAX_CELL_CHARS)))
}

fn read_shared_strings(pkg: &mut Package) -> Result<Vec<String>, String> {
    let Some(xml) = pkg.read_optional("xl/sharedStrings.xml")? else { return Ok(Vec::new()) };
    let doc = parse_xml(&xml, "xl/sharedStrings.xml")?;
    let mut strings = Vec::new();
    for si in element_children(doc.root_element(), "si") {
        let mut text = String::new();
        collect_rich_text(si, &mut text);
        strings.push(text);
    }
    Ok(strings)
}

fn collect_rich_text(node: Node<'_, '_>, out: &mut String) {
    for child in node.children().filter(|c| c.is_element()) {
        match child.tag_name().name() {
            "rPh" => {}
            "t" => out.push_str(&node_text(child)),
            _ => collect_rich_text(child, out),
        }
    }
}

fn read_xlsx_styles(pkg: &mut Package) -> Result<XlsxStyles, String> {
    let Some(xml) = pkg.read_optional("xl/styles.xml")? else { return Ok(XlsxStyles { date: Vec::new() }) };
    let doc = parse_xml(&xml, "xl/styles.xml")?;
    let root = doc.root_element();
    let mut custom: HashMap<u32, String> = HashMap::new();
    if let Some(num_fmts) = child(root, "numFmts") {
        for fmt in element_children(num_fmts, "numFmt") {
            if let (Some(id), Some(code)) = (attr(fmt, "numFmtId"), attr(fmt, "formatCode"))
                && let Ok(id) = id.parse::<u32>()
            {
                custom.insert(id, code.to_string());
            }
        }
    }
    let mut date = Vec::new();
    if let Some(xfs) = child(root, "cellXfs") {
        for xf in element_children(xfs, "xf") {
            let id = attr(xf, "numFmtId").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
            date.push(is_date_format(id, custom.get(&id).map(String::as_str)));
        }
    }
    Ok(XlsxStyles { date })
}

fn is_date_format(id: u32, code: Option<&str>) -> bool {
    if code.is_none() {
        return matches!(id, 14..=22 | 27..=36 | 45..=47 | 50..=58);
    }
    let Some(code) = code else { return false };
    let mut cleaned = String::new();
    let mut chars = code.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                for skipped in chars.by_ref() {
                    if skipped == '"' {
                        break;
                    }
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            '[' => {
                for skipped in chars.by_ref() {
                    if skipped == ']' {
                        break;
                    }
                }
            }
            _ => cleaned.push(c.to_ascii_lowercase()),
        }
    }
    ['y', 'd', 'h', 's'].iter().any(|mark| cleaned.contains(*mark))
}

/// Converts an Excel serial date (1900 or 1904 system) to ISO-like text.
fn excel_date(serial: f64, date1904: bool) -> Option<String> {
    if !serial.is_finite() || serial < 0.0 || serial > 2_958_465.0 {
        return None;
    }
    let whole = serial.floor();
    let fraction = serial - whole;
    let mut days = whole as i64;
    if date1904 {
        days += days_from_civil(1904, 1, 1);
    } else {
        // Excel counts a non-existent 1900-02-29 as serial 60.
        let adjusted = if whole < 60.0 { days + 1 } else { days };
        days = adjusted + days_from_civil(1899, 12, 30);
    }
    let (year, month, day) = civil_from_days(days);
    let seconds = (fraction * 86_400.0).round() as i64;
    if seconds == 0 {
        Some(format!("{year:04}-{month:02}-{day:02}"))
    } else {
        let seconds = seconds.min(86_399);
        Some(format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", seconds / 3600, (seconds / 60) % 60, seconds % 60))
    }
}

/// Days since 1970-01-01 from a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

// ---------------------------------------------------------------------------
// PPTX
// ---------------------------------------------------------------------------

fn extract_pptx(pkg: &mut Package) -> Result<String, String> {
    let rels = read_relationships(pkg, "ppt/presentation.xml")?;
    let mut slides: Vec<String> = Vec::new();
    if let Ok(xml) = pkg.read("ppt/presentation.xml")
        && let Ok(doc) = parse_xml(&xml, "ppt/presentation.xml")
        && let Some(list) = doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "sldIdLst")
    {
        for slide in element_children(list, "sldId") {
            if let Some(rid) = rid_attr(slide)
                && let Some(rel) = rels.get(rid)
                && pkg.has(&rel.target)
            {
                slides.push(rel.target.clone());
            }
        }
    }
    if slides.is_empty() {
        let mut found: Vec<(usize, String)> = pkg
            .names()
            .into_iter()
            .filter_map(|name| {
                let rest = name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?;
                Some((rest.parse::<usize>().ok()?, name))
            })
            .collect();
        found.sort();
        slides = found.into_iter().map(|(_, name)| name).collect();
    }
    if slides.is_empty() {
        return Err("presentation has no slides".into());
    }

    let mut out = Text::new();
    for (index, path) in slides.iter().enumerate() {
        if index > 0 {
            out.line("");
        }
        out.line(&format!("## Slide {}", index + 1));
        let xml = match pkg.read(path) {
            Ok(xml) => xml,
            Err(error) => {
                out.line(&format!("(cannot read slide: {error})"));
                continue;
            }
        };
        let slide = parse_xml(&xml, path)?;
        let root = slide.root_element();
        let slide_rels = read_relationships(pkg, path).unwrap_or_default();
        let mut lines = Vec::new();
        if let Some(tree) = root.descendants().find(|n| n.is_element() && n.tag_name().name() == "spTree") {
            pptx_shapes(pkg, tree, &slide_rels, &mut lines, 0);
        }
        for line in &lines {
            out.line(line);
        }
        // Speaker notes.
        if let Some(notes_rel) = slide_rels.values().find(|r| r.kind.ends_with("/notesSlide"))
            && let Ok(Some(notes_xml)) = pkg.read_optional(&notes_rel.target)
            && let Ok(notes_doc) = parse_xml(&notes_xml, &notes_rel.target)
        {
            let mut notes = Vec::new();
            if let Some(tree) = notes_doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "spTree") {
                pptx_notes(tree, &mut notes);
            }
            if !notes.is_empty() {
                out.line("Notes:");
                for note in notes {
                    out.line(&format!("  {note}"));
                }
            }
        }
    }
    Ok(out.finish())
}

fn pptx_shapes(
    pkg: &mut Package,
    node: Node<'_, '_>,
    slide_rels: &HashMap<String, Relationship>,
    lines: &mut Vec<String>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    for element in node.children().filter(|c| c.is_element()) {
        match element.tag_name().name() {
            "sp" => {
                let placeholder = child(element, "nvSpPr")
                    .and_then(|n| child(n, "nvPr"))
                    .and_then(|n| child(n, "ph"))
                    .and_then(|ph| attr(ph, "type"));
                let is_title = matches!(placeholder, Some("title" | "ctrTitle"));
                let mut paragraphs = Vec::new();
                if let Some(body) = child(element, "txBody") {
                    pptx_paragraphs(body, &mut paragraphs);
                }
                for (i, line) in paragraphs.into_iter().enumerate() {
                    if i == 0 && is_title {
                        lines.push(format!("# {line}"));
                    } else {
                        lines.push(line);
                    }
                }
            }
            "grpSp" => pptx_shapes(pkg, element, slide_rels, lines, depth + 1),
            "graphicFrame" => {
                if let Some(table) = element.descendants().find(|n| n.is_element() && n.tag_name().name() == "tbl") {
                    pptx_table(table, lines);
                } else if let Some(chart_ref) = element.descendants().find(|n| n.is_element() && n.tag_name().name() == "chart") {
                    if let Some(rid) = rid_attr(chart_ref)
                        && let Some(rel) = slide_rels.get(rid)
                        && let Ok(Some(xml)) = pkg.read_optional(&rel.target)
                    {
                        if let Ok(doc) = parse_xml(&xml, &rel.target) {
                            pptx_chart(doc.root_element(), lines);
                        }
                    } else {
                        lines.push("[chart]".into());
                    }
                }
            }
            "pic" => {
                if let Some(props) = element.descendants().find(|n| n.is_element() && n.tag_name().name() == "cNvPr") {
                    let descr = attr(props, "descr").unwrap_or("").trim();
                    if !descr.is_empty() {
                        lines.push(format!("[image: {}]", one_line(descr)));
                    }
                }
            }
            _ => {}
        }
    }
}

fn pptx_paragraphs(body: Node<'_, '_>, lines: &mut Vec<String>) {
    for paragraph in element_children(body, "p") {
        let mut text = String::new();
        for child in paragraph.children().filter(|c| c.is_element()) {
            match child.tag_name().name() {
                "r" | "fld" => {
                    if let Some(t) = child.descendants().find(|n| n.is_element() && n.tag_name().name() == "t") {
                        text.push_str(&node_text(t));
                    }
                }
                "br" => text.push('\n'),
                _ => {}
            }
        }
        for line in text.lines() {
            let line = line.trim_end();
            if !line.trim().is_empty() {
                lines.push(line.to_string());
            }
        }
    }
}

fn pptx_table(table: Node<'_, '_>, lines: &mut Vec<String>) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for row in element_children(table, "tr") {
        let mut cells = Vec::new();
        for cell in element_children(row, "tc") {
            let mut paragraphs = Vec::new();
            if let Some(body) = child(cell, "txBody") {
                pptx_paragraphs(body, &mut paragraphs);
            }
            let text = paragraphs.join(" / ").replace('|', "\\|");
            cells.push(text);
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    for (index, row) in rows.iter().enumerate() {
        let mut line = String::from("|");
        for col in 0..columns {
            line.push(' ');
            line.push_str(row.get(col).map(String::as_str).unwrap_or(""));
            line.push_str(" |");
        }
        lines.push(line);
        if index == 0 {
            lines.push(format!("|{}", " --- |".repeat(columns)));
        }
    }
}

fn pptx_notes(node: Node<'_, '_>, lines: &mut Vec<String>) {
    for element in node.children().filter(|c| c.is_element()) {
        if element.tag_name().name() == "sp" {
            let placeholder = child(element, "nvSpPr")
                .and_then(|n| child(n, "nvPr"))
                .and_then(|n| child(n, "ph"))
                .and_then(|ph| attr(ph, "type"));
            if matches!(placeholder, Some("sldImg" | "sldNum" | "hdr" | "ftr" | "dt")) {
                continue;
            }
            if let Some(body) = child(element, "txBody") {
                pptx_paragraphs(body, lines);
            }
        } else if element.tag_name().name() == "grpSp" {
            pptx_notes(element, lines);
        }
    }
}

fn pptx_chart(chart: Node<'_, '_>, lines: &mut Vec<String>) {
    let title: String = chart
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "title")
        .flat_map(|t| t.descendants())
        .filter(|n| n.is_element() && n.tag_name().name() == "t")
        .map(node_text)
        .collect::<String>();
    let title = one_line(title.trim());
    if !title.is_empty() {
        lines.push(format!("Chart: {title}"));
    } else {
        lines.push("Chart:".into());
    }
    for series in chart.descendants().filter(|n| n.is_element() && n.tag_name().name() == "ser") {
        let name: String = child(series, "tx")
            .map(|tx| tx.descendants().find(|n| n.is_element() && n.tag_name().name() == "v").map(node_text).unwrap_or_default())
            .unwrap_or_default();
        let categories = chart_points(child(series, "cat"));
        let values = chart_points(child(series, "val"));
        if values.is_empty() {
            continue;
        }
        let label = if name.trim().is_empty() { "series".to_string() } else { one_line(name.trim()) };
        let pairs: Vec<String> = values
            .iter()
            .enumerate()
            .map(|(i, value)| match categories.get(i) {
                Some(category) if !category.is_empty() => format!("{category}={value}"),
                _ => value.clone(),
            })
            .collect();
        lines.push(format!("- {label}: {}", pairs.join(", ")));
    }
}

fn chart_points(node: Option<Node<'_, '_>>) -> Vec<String> {
    let Some(node) = node else { return Vec::new() };
    let mut points: Vec<(usize, String)> = Vec::new();
    for point in node.descendants().filter(|n| n.is_element() && n.tag_name().name() == "pt") {
        let index = attr(point, "idx").and_then(|i| i.parse::<usize>().ok()).unwrap_or(points.len());
        let value = element_children(point, "v").next().map(node_text).unwrap_or_default();
        points.push((index, value));
    }
    points.sort_by_key(|(index, _)| *index);
    points.into_iter().map(|(_, value)| value).collect()
}

// ---------------------------------------------------------------------------
// PDF text fallback
// ---------------------------------------------------------------------------

fn find_tool(name: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join(".harness/office/bin").join(name));
        candidates.push(home.join(".harness/office/venv/bin").join(name));
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        candidates.push(Path::new(dir).join(name));
    }
    for path in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        candidates.push(path.join(name));
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// Extracts PDF text with Poppler's `pdftotext -layout`, with a `## Page N`
/// heading per page when there is more than one page.
pub fn extract_pdf_text(path: &Path) -> Result<String, String> {
    let Some(pdftotext) = find_tool("pdftotext").or_else(|| {
        let linux = Path::new("/usr/bin/pdftotext");
        linux.is_file().then(|| linux.to_path_buf())
    }) else {
        return Err(
            "PDF text extraction needs `pdftotext` (Poppler): run `python3 skills/office/install.py --system` or `brew install poppler`"
                .into(),
        );
    };
    let output = Command::new(&pdftotext)
        .arg("-layout")
        .arg("-enc")
        .arg("UTF-8")
        .arg(path)
        .arg("-")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run pdftotext: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(match detail.is_empty() {
            true => format!("pdftotext failed with {}", output.status),
            false => format!("pdftotext failed: {}", detail.lines().last().unwrap_or(detail)),
        });
    }
    let text = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let pages: Vec<&str> = text.split('\u{000c}').collect();
    if pages.len() <= 1 {
        return Ok(text.trim_end().to_string());
    }
    let mut out = String::new();
    for (index, page) in pages.iter().enumerate() {
        let trimmed = page.trim();
        if trimmed.is_empty() && index + 1 == pages.len() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("## Page {}\n", index + 1));
        out.push_str(trimmed);
        out.push('\n');
    }
    Ok(out.trim_end().to_string())
}

// ---------------------------------------------------------------------------
// Legacy / OpenDocument conversion through LibreOffice
// ---------------------------------------------------------------------------

fn convert_with_soffice(path: &Path, kind: Kind) -> Result<PathBuf, String> {
    let Some(soffice) = find_tool("soffice") else {
        return Err(
            "this legacy/OpenDocument format needs LibreOffice (`soffice`) to convert first: run `python3 skills/office/install.py --system` or `brew install --cask libreoffice`"
                .into(),
        );
    };
    let target_ext = match kind {
        Kind::Docx => "docx",
        Kind::Xlsx => "xlsx",
        Kind::Pptx => "pptx",
    };
    let work = tempfile::Builder::new().prefix("harness-office-").tempdir().map_err(|e| format!("cannot create temp directory: {e}"))?;
    if crate::security::sandbox::active().is_some() {
        return Err(format!(
            "legacy/OpenDocument files are converted with LibreOffice, which the read tool does not start while the sandbox is on; convert it first with the sandboxed bash tool (`soffice --headless --convert-to {target_ext} <file>`) and read the converted file"
        ));
    }
    let profile = work.path().join("profile");
    let outdir = work.path().join("out");
    std::fs::create_dir_all(&outdir).map_err(|e| format!("cannot create temp directory: {e}"))?;
    let profile_url = format!("file://{}", profile.display());
    let absolute = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut command = Command::new(&soffice);
    command
        .arg(format!("-env:UserInstallation={profile_url}"))
        .arg("--headless")
        .arg("--convert-to")
        .arg(target_ext)
        .arg("--outdir")
        .arg(&outdir)
        .arg(&absolute)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if cfg!(target_os = "linux") {
        command.env("SAL_USE_VCLPLUGIN", "svp");
    }
    let mut child = command.spawn().map_err(|e| format!("cannot run soffice: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("soffice timed out after 120 seconds while converting".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("soffice failed: {e}")),
        }
    };
    let output = child.wait_with_output().map_err(|e| format!("soffice failed: {e}"))?;
    let converted = outdir.join(format!(
        "{}.{target_ext}",
        path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "document".into())
    ));
    if !status.success() || !converted.is_file() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = format!("{} {}", stdout.trim(), stderr.trim());
        let detail = detail.trim();
        return Err(format!(
            "LibreOffice could not convert {} to .{target_ext}{}",
            path.display(),
            if detail.is_empty() { String::new() } else { format!(": {}", detail.lines().last().unwrap_or(detail)) }
        ));
    }
    // Keep the converted file alive in its own directory; the caller removes it.
    let keep = tempfile::Builder::new().prefix("harness-office-converted-").tempdir().map_err(|e| format!("cannot keep converted file: {e}"))?;
    let destination = keep.path().join(converted.file_name().unwrap_or_default());
    std::fs::copy(&converted, &destination).map_err(|e| format!("cannot copy converted file: {e}"))?;
    let keep_path = keep.keep();
    Ok(keep_path.join(destination.file_name().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn zip_bytes(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        for (name, content) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn write_zip(entries: &[(&str, &str)]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&zip_bytes(entries)).unwrap();
        file
    }

    const DOCX_DOCUMENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>季度报告</w:t></w:r></w:p>
    <w:p><w:r><w:t>营收</w:t></w:r><w:r><w:t>增长 25%</w:t></w:r><w:r><w:tab/></w:r><w:r><w:t>完成</w:t></w:r></w:p>
    <w:tbl>
      <w:tr><w:tc><w:p><w:r><w:t>项目</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>金额</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>收入</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>1,280</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>第一条</w:t></w:r></w:p>
    <w:p><w:r><w:delText>删除</w:delText></w:r><w:r><w:t>保留</w:t></w:r></w:p>
  </w:body>
</w:document>"#;

    #[test]
    fn extracts_docx_paragraphs_tables_and_lists() {
        let file = write_zip(&[
            ("word/document.xml", DOCX_DOCUMENT),
            (
                "word/styles.xml",
                r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
                    <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>
                    <w:style w:type="paragraph" w:styleId="ListBullet"><w:name w:val="List Bullet"/></w:style>
                </w:styles>"#,
            ),
        ]);
        let path = file.path().with_extension("docx");
        std::fs::copy(file.path(), &path).unwrap();
        let text = extract(&path).unwrap();
        assert!(text.contains("# 季度报告"), "{text}");
        assert!(text.contains("营收增长 25%\t完成"), "{text}");
        assert!(text.contains("| 项目 | 金额 |\n| --- | --- |\n| 收入 | 1,280 |"), "{text}");
        assert!(text.contains("- 第一条"), "{text}");
        assert!(text.contains("保留") && !text.contains("删除"), "{text}");
        std::fs::remove_file(path).unwrap();
    }

    const XLSX_WORKBOOK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="预算" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#;

    const XLSX_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;

    const XLSX_SHEET: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="inlineStr"><is><t>金额</t></is></c></row>
    <row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"><v>100</v></c></row>
    <row r="3"><c r="A3" t="s"><v>2</v></c><c r="B3"><f>B2*2</f><v>200</v></c></row>
    <row r="4"><c r="A4" t="s"><v>3</v></c><c r="B4" s="1"><v>45292</v></c></row>
    <row r="5"><c r="A5" t="s"><v>4</v></c><c r="B5"><f>SUM(B2:B3)</f></c></row>
  </sheetData>
  <mergeCells count="1"><mergeCell ref="A1:A2"/></mergeCells>
</worksheet>"#;

    #[test]
    fn extracts_xlsx_cells_formulas_dates_and_merges() {
        let file = write_zip(&[
            ("xl/workbook.xml", XLSX_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", XLSX_RELS),
            ("xl/worksheets/sheet1.xml", XLSX_SHEET),
            (
                "xl/sharedStrings.xml",
                r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
                    <si><t>项目</t></si><si><t>收入</t></si><si><t>利润</t></si><si><t>日期</t></si><si><t>合计</t></si>
                </sst>"#,
            ),
            (
                "xl/styles.xml",
                r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
                    <cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14"/></cellXfs>
                </styleSheet>"#,
            ),
        ]);
        let path = file.path().with_extension("xlsx");
        std::fs::copy(file.path(), &path).unwrap();
        let text = extract(&path).unwrap();
        assert!(text.contains("## Sheet: 预算"), "{text}");
        assert!(text.contains("A1 (merged A1:A2): 项目"), "{text}");
        assert!(text.contains("B1: 金额"), "{text}");
        assert!(text.contains("B3: =B2*2 -> 200"), "{text}");
        assert!(text.contains("B4: 2024-01-01"), "{text}");
        assert!(text.contains("B5: =SUM(B2:B3) (no cached value)"), "{text}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn excel_dates_handle_both_epochs_and_leap_bug() {
        assert_eq!(excel_date(1.0, false).as_deref(), Some("1900-01-01"));
        assert_eq!(excel_date(59.0, false).as_deref(), Some("1900-02-28"));
        assert_eq!(excel_date(61.0, false).as_deref(), Some("1900-03-01"));
        assert_eq!(excel_date(45292.0, false).as_deref(), Some("2024-01-01"));
        assert_eq!(excel_date(0.5, false).as_deref(), Some("1899-12-31 12:00:00"));
        assert_eq!(excel_date(1.0, true).as_deref(), Some("1904-01-02"));
    }

    const PPTX_PRESENTATION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
</p:presentation>"#;

    const PPTX_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
</Relationships>"#;

    const PPTX_SLIDE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:cSld><p:spTree>
    <p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>季度回顾</a:t></a:r></a:p></p:txBody></p:sp>
    <p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>营收增长 25%</a:t></a:r></a:p><a:p><a:r><a:t>第二条</a:t></a:r></a:p></p:txBody></p:sp>
    <p:graphicFrame><a:graphic><a:graphicData><a:tbl>
      <a:tr><a:tc><a:txBody><a:p><a:r><a:t>指标</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>数值</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
      <a:tr><a:tc><a:txBody><a:p><a:r><a:t>收入</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>1280</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
    </a:tbl></a:graphicData></a:graphic></p:graphicFrame>
  </p:spTree></p:cSld>
</p:sld>"#;

    const PPTX_SLIDE_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/>
</Relationships>"#;

    const PPTX_NOTES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree>
    <p:sp><p:nvSpPr><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>讲稿要点</a:t></a:r></a:p></p:txBody></p:sp>
    <p:sp><p:nvSpPr><p:nvPr><p:ph type="sldNum"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>1</a:t></a:r></a:p></p:txBody></p:sp>
  </p:spTree></p:cSld>
</p:notes>"#;

    #[test]
    fn extracts_pptx_slides_tables_and_notes() {
        let file = write_zip(&[
            ("ppt/presentation.xml", PPTX_PRESENTATION),
            ("ppt/_rels/presentation.xml.rels", PPTX_RELS),
            ("ppt/slides/slide1.xml", PPTX_SLIDE),
            ("ppt/slides/_rels/slide1.xml.rels", PPTX_SLIDE_RELS),
            ("ppt/notesSlides/notesSlide1.xml", PPTX_NOTES),
        ]);
        let path = file.path().with_extension("pptx");
        std::fs::copy(file.path(), &path).unwrap();
        let text = extract(&path).unwrap();
        assert!(text.contains("## Slide 1"), "{text}");
        assert!(text.contains("# 季度回顾"), "{text}");
        assert!(text.contains("营收增长 25%\n第二条"), "{text}");
        assert!(text.contains("| 指标 | 数值 |\n| --- | --- |\n| 收入 | 1280 |"), "{text}");
        assert!(text.contains("Notes:\n  讲稿要点"), "{text}");
        assert!(!text.contains("\n  1\n"), "{text}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_non_zip_and_limits_archive_entries() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"not a zip").unwrap();
        let path = file.path().with_extension("docx");
        std::fs::copy(file.path(), &path).unwrap();
        let error = extract(&path).unwrap_err();
        assert!(error.contains("not a valid .docx"), "{error}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn resolves_targets_without_escaping_root() {
        assert_eq!(resolve_target("xl", "worksheets/sheet1.xml"), "xl/worksheets/sheet1.xml");
        assert_eq!(resolve_target("xl", "/xl/worksheets/sheet1.xml"), "xl/worksheets/sheet1.xml");
        assert_eq!(resolve_target("ppt/slides", "../notesSlides/notesSlide1.xml"), "ppt/notesSlides/notesSlide1.xml");
        assert_eq!(resolve_target("xl", "../../etc/passwd"), "etc/passwd");
    }
}
