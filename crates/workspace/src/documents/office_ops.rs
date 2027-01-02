//! Semantic Office operations (P4a) implemented as in-memory OOXML
//! transformations. Every operation parses the affected parts, splices the
//! smallest possible XML change, validates well-formedness, rewrites the zip
//! preserving untouched entries via raw_copy_file (and metadata for changed
//! entries), and re-runs the zip safety guard before returning.

use super::office::{docx_block_ids, local_name};
use super::{CellValue, DocError, DocOpKind, DocumentFormat, SheetRef, Underline};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::io::{Cursor, Read, Write};

const MAX_XML_BUDGET: usize = 16 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 1_000_000;
const MAX_FORMULA_BYTES: usize = 8_192;
const MAX_STYLE_LEN: usize = 128;

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";

fn invalid(message: impl Into<String>) -> DocError {
    DocError::InvalidInput(message.into())
}

fn unsupported(message: impl Into<String>) -> DocError {
    DocError::Unsupported(message.into())
}

fn read_only(message: impl Into<String>) -> DocError {
    DocError::ReadOnly(message.into())
}

fn parse<'a>(xml: &'a str) -> Result<Document<'a>, DocError> {
    Document::parse(xml).map_err(|e| invalid(format!("OOXML 解析失败: {e}")))
}

fn raw<'a>(xml: &'a str, node: Node<'_, '_>) -> &'a str {
    &xml[node.range()]
}

fn attr_val<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attr| attr.name() == name)
        .map(|attr| attr.value())
}

fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attr(text: &str) -> String {
    escape_text(text).replace('"', "&quot;")
}

fn validate_text(text: &str, allow_newlines: bool) -> Result<(), DocError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(invalid("文本不能超过 1 MB"));
    }
    for ch in text.chars() {
        let allowed_control = allow_newlines && matches!(ch, '\n' | '\r' | '\t');
        if (ch.is_control() && !allowed_control) || matches!(ch, '\u{fffe}' | '\u{ffff}') {
            return Err(invalid("文本包含非法控制字符"));
        }
    }
    Ok(())
}

fn validate_style(style: &str) -> Result<String, DocError> {
    let trimmed = style.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_STYLE_LEN {
        return Err(invalid("无效的样式名"));
    }
    if !trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
    {
        return Err(invalid(format!("无效的样式名: {style}")));
    }
    Ok(trimmed.to_owned())
}

fn normalize_color(color: &str) -> Result<String, DocError> {
    let trimmed = color.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Ok("auto".into());
    }
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(invalid(format!("无效的颜色值: {color}")));
    }
    Ok(hex.to_ascii_uppercase())
}

enum UnderlineChange {
    Remove,
    Set(String),
}

fn underline_change(value: &Underline) -> Result<UnderlineChange, DocError> {
    match value {
        Underline::Flag(false) => Ok(UnderlineChange::Remove),
        Underline::Flag(true) => Ok(UnderlineChange::Set("single".into())),
        Underline::Style(style) => {
            let trimmed = style.trim();
            if trimmed.eq_ignore_ascii_case("none") {
                return Ok(UnderlineChange::Remove);
            }
            if trimmed.is_empty()
                || trimmed.len() > 32
                || !trimmed
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
            {
                return Err(invalid(format!("无效的下划线样式: {style}")));
            }
            Ok(UnderlineChange::Set(trimmed.to_owned()))
        }
    }
}

fn normalize_formula(input: &str) -> Result<String, DocError> {
    if input.len() > MAX_FORMULA_BYTES {
        return Err(invalid("公式过长"));
    }
    if input
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{fffe}' | '\u{ffff}'))
    {
        return Err(invalid("公式包含非法控制字符"));
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(invalid("公式不能为空"));
    }
    let formula = trimmed.strip_prefix('=').unwrap_or(trimmed).trim();
    if formula.is_empty() || formula.starts_with('=') {
        return Err(invalid("公式格式无效"));
    }
    let mut in_string = false;
    let mut parens: i32 = 0;
    let mut brackets: i32 = 0;
    let mut chars = formula.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_string {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_string = false;
                }
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' => parens += 1,
            ')' => {
                parens -= 1;
                if parens < 0 {
                    return Err(invalid("公式括号不匹配"));
                }
            }
            '[' => brackets += 1,
            ']' => {
                brackets -= 1;
                if brackets < 0 {
                    return Err(invalid("公式括号不匹配"));
                }
            }
            _ => {}
        }
    }
    if in_string || parens != 0 || brackets != 0 {
        return Err(invalid("公式引号或括号不匹配"));
    }
    if formula.chars().last().is_some_and(|last| {
        matches!(
            last,
            '+' | '-' | '*' | '/' | '^' | '&' | '=' | '<' | '>' | ',' | ':'
        )
    }) {
        return Err(invalid("公式不完整"));
    }
    Ok(formula.to_owned())
}

// ---------- zip package I/O ----------

fn read_part(bytes: &[u8], name: &str, budget: &mut usize) -> Result<Option<String>, DocError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| invalid(format!("无法打开 Office 压缩包: {e}")))?;
    if !archive.file_names().any(|part| part == name) {
        return Ok(None);
    }
    let file = archive
        .by_name(name)
        .map_err(|e| invalid(format!("无法读取 {name}: {e}")))?;
    let mut xml = String::new();
    file.take(*budget as u64 + 1)
        .read_to_string(&mut xml)
        .map_err(|e| invalid(format!("{name} 不是有效的 UTF-8 XML: {e}")))?;
    if xml.len() > *budget {
        return Err(invalid("文档内容过大，无法在侧栏编辑"));
    }
    *budget -= xml.len();
    Ok(Some(xml))
}

fn read_required(bytes: &[u8], name: &str, budget: &mut usize) -> Result<String, DocError> {
    read_part(bytes, name, budget)?.ok_or_else(|| invalid(format!("文档缺少部件: {name}")))
}

fn rewrite_zip(bytes: &[u8], changed: &HashMap<String, String>) -> Result<Vec<u8>, DocError> {
    super::zip_guard::validate_zip(bytes)
        .map_err(|e| invalid(format!("压缩包安全校验失败: {e}")))?;
    for (name, xml) in changed {
        parse(xml).map_err(|e| invalid(format!("生成的 {name} XML 无效: {}", e.message())))?;
    }
    let mut src = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| invalid(format!("无法打开 Office 压缩包: {e}")))?;
    let names: Vec<String> = src.file_names().map(str::to_owned).collect();
    for name in changed.keys() {
        if !names.iter().any(|candidate| candidate == name) {
            return Err(invalid(format!("文档缺少部件: {name}")));
        }
    }
    let mut dst = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..src.len() {
        let file = src
            .by_index(index)
            .map_err(|e| invalid(format!("读取压缩包条目失败: {e}")))?;
        let name = file.name().to_owned();
        if let Some(xml) = changed.get(&name) {
            let options = file.options();
            drop(file);
            dst.start_file(&name, options)
                .map_err(|e| invalid(format!("写入 {name} 失败: {e}")))?;
            dst.write_all(xml.as_bytes())
                .map_err(|e| invalid(format!("写入 {name} 失败: {e}")))?;
        } else {
            dst.raw_copy_file(file)
                .map_err(|e| invalid(format!("复制压缩包条目失败: {e}")))?;
        }
    }
    let out = dst
        .finish()
        .map_err(|e| invalid(format!("写入 Office 压缩包失败: {e}")))?
        .into_inner();
    super::zip_guard::validate_zip(&out)
        .map_err(|e| invalid(format!("写回后的压缩包校验失败: {e}")))?;
    Ok(out)
}

// ---------- XML splicing helpers ----------

fn splice(xml: &str, mut edits: Vec<(usize, usize, String)>) -> Result<String, DocError> {
    edits.sort_by_key(|(start, end, _)| (*start, *end));
    let mut out = String::with_capacity(xml.len() + 64);
    let mut cursor = 0;
    for (start, end, replacement) in edits {
        if start < cursor || end > xml.len() || start > end {
            return Err(invalid("OOXML 编辑范围重叠"));
        }
        if !xml.is_char_boundary(start) || !xml.is_char_boundary(end) {
            return Err(invalid("OOXML 编辑范围无效"));
        }
        out.push_str(&xml[cursor..start]);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(&xml[cursor..]);
    parse(&out)?;
    Ok(out)
}

fn tag_prefix(raw_tag: &str) -> String {
    let name = raw_tag
        .trim_start_matches('<')
        .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
        .next()
        .unwrap_or("");
    name.split_once(':')
        .map(|(prefix, _)| format!("{prefix}:"))
        .unwrap_or_default()
}

fn open_tag_end(raw_tag: &str) -> Result<usize, DocError> {
    let mut quote: Option<char> = None;
    for (index, ch) in raw_tag.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Ok(index + 1),
            None => {}
        }
    }
    Err(invalid("OOXML 标签不完整"))
}

fn tag_parts(raw_tag: &str) -> Result<(String, bool), DocError> {
    let end = open_tag_end(raw_tag)?;
    let head = &raw_tag[..end];
    let inner = head.strip_suffix('>').unwrap_or(head);
    let self_closing = inner.trim_end().ends_with('/');
    let inner = if self_closing {
        inner.strip_suffix('/').unwrap_or(inner)
    } else {
        inner
    };
    Ok((inner.trim_end().to_owned(), self_closing))
}

fn close_tag_start(
    xml: &str,
    node: Node<'_, '_>,
    name: &str,
    prefix: &str,
) -> Result<usize, DocError> {
    let close = format!("</{prefix}{name}>");
    let raw_node = raw(xml, node);
    let position = raw_node
        .rfind(&close)
        .ok_or_else(|| invalid(format!("OOXML 缺少结束标签: {name}")))?;
    Ok(node.range().start + position)
}

fn remove_attr_xml(xml: &str, node: Node<'_, '_>, name: &str) -> String {
    let mut raw_node = raw(xml, node).to_owned();
    if let Some(attr) = node.attributes().find(|attr| attr.name() == name) {
        let start = attr.range().start.saturating_sub(node.range().start);
        let end = attr.range().end.saturating_sub(node.range().start);
        if start < end
            && end <= raw_node.len()
            && raw_node.is_char_boundary(start)
            && raw_node.is_char_boundary(end)
        {
            raw_node.replace_range(start..end, "");
        }
    }
    raw_node
}

fn ns_prefix_for_attr(node: Node<'_, '_>, uri: &str) -> Result<String, DocError> {
    if let Some(prefix) = node.lookup_prefix(uri) {
        if !prefix.is_empty() {
            return Ok(format!("{prefix}:"));
        }
    }
    for ns in node.namespaces() {
        if ns.uri() == uri {
            if let Some(name) = ns.name() {
                return Ok(format!("{name}:"));
            }
        }
    }
    Err(unsupported("无法解析 OOXML 命名空间前缀"))
}

// ---------- entry point ----------

pub fn apply_op(
    bytes: &[u8],
    format: DocumentFormat,
    kind: &DocOpKind,
) -> Result<Vec<u8>, DocError> {
    match kind {
        DocOpKind::SetCell { sheet, cell, value } => {
            require_format(format, DocumentFormat::Xlsx, "set_cell")?;
            xlsx_set_cell(bytes, sheet, cell, value)
        }
        DocOpKind::SetFormula {
            sheet,
            cell,
            formula,
        } => {
            require_format(format, DocumentFormat::Xlsx, "set_formula")?;
            xlsx_set_formula(bytes, sheet, cell, formula)
        }
        DocOpKind::InsertParagraph { .. }
        | DocOpKind::DeleteParagraph { .. }
        | DocOpKind::SetParagraphStyle { .. }
        | DocOpKind::SetRunFormat { .. }
        | DocOpKind::SetTableCell { .. } => {
            require_format(format, DocumentFormat::Docx, "docx 操作")?;
            docx_apply(bytes, kind)
        }
        DocOpKind::SetShapeBounds { .. } => {
            require_format(format, DocumentFormat::Pptx, "set_shape_bounds")?;
            pptx_bounds(bytes, kind)
        }
        DocOpKind::SetShapeText { .. } => {
            require_format(format, DocumentFormat::Pptx, "set_shape_text")?;
            pptx_set_shape_text(bytes, kind)
        }
        _ => Err(invalid("不是语义 Office 操作")),
    }
}

fn require_format(
    actual: DocumentFormat,
    expected: DocumentFormat,
    name: &str,
) -> Result<(), DocError> {
    if actual != expected {
        return Err(invalid(format!("{name} 仅适用于对应的 Office 格式")));
    }
    Ok(())
}

// ---------- XLSX ----------

fn parse_cell_ref(input: &str) -> Result<(u32, u32), DocError> {
    let text = input.trim();
    let mut chars = text.chars().peekable();
    if chars.peek() == Some(&'$') {
        chars.next();
    }
    let mut col: u32 = 0;
    let mut letters = 0;
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_alphabetic() {
            let value = ch.to_ascii_uppercase() as u32 - 'A' as u32 + 1;
            col = col
                .checked_mul(26)
                .and_then(|value_col| value_col.checked_add(value))
                .ok_or_else(|| invalid(format!("无效的单元格地址: {input}")))?;
            letters += 1;
            chars.next();
        } else {
            break;
        }
    }
    if letters == 0 || letters > 3 || col == 0 || col > 16_383 {
        return Err(invalid(format!("无效的单元格地址: {input}")));
    }
    if chars.peek() == Some(&'$') {
        chars.next();
    }
    let mut row: u32 = 0;
    let mut digits = 0;
    for ch in chars {
        if !ch.is_ascii_digit() {
            return Err(invalid(format!("无效的单元格地址: {input}")));
        }
        row = row
            .checked_mul(10)
            .and_then(|value| value.checked_add(ch as u32 - '0' as u32))
            .ok_or_else(|| invalid(format!("无效的单元格地址: {input}")))?;
        digits += 1;
    }
    if digits == 0 || digits > 7 || row == 0 || row > 1_048_576 {
        return Err(invalid(format!("无效的单元格地址: {input}")));
    }
    Ok((col, row))
}

fn col_name(mut col: u32) -> String {
    let mut out = Vec::new();
    while col > 0 {
        let rem = (col - 1) % 26;
        out.push((b'A' + rem as u8) as char);
        col = (col - 1) / 26;
    }
    out.iter().rev().collect()
}

fn cell_name(col: u32, row: u32) -> String {
    format!("{}{}", col_name(col), row)
}

fn normalize_rel_target(target: &str) -> String {
    if let Some(rest) = target.strip_prefix('/') {
        return rest.to_owned();
    }
    let mut parts: Vec<&str> = vec!["xl"];
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn resolve_sheet_part(bytes: &[u8], sheet: &SheetRef) -> Result<String, DocError> {
    match sheet {
        SheetRef::Index(num) => {
            if *num == 0 {
                return Err(invalid("无效的工作表编号"));
            }
            Ok(format!("xl/worksheets/sheet{num}.xml"))
        }
        SheetRef::Name(name) => {
            let name = name.trim();
            if name.is_empty() {
                return Err(invalid("工作表名称不能为空"));
            }
            let mut budget = MAX_XML_BUDGET;
            let workbook = read_part(bytes, "xl/workbook.xml", &mut budget)?
                .ok_or_else(|| invalid("工作簿缺少 workbook.xml"))?;
            let rels = read_part(bytes, "xl/_rels/workbook.xml.rels", &mut budget)?;
            let workbook_doc = parse(&workbook)?;
            let mut targets: HashMap<String, String> = HashMap::new();
            if let Some(rels_xml) = rels {
                let rels_doc = parse(&rels_xml)?;
                for rel in rels_doc
                    .descendants()
                    .filter(|node| local_name(&node) == "Relationship")
                {
                    if let (Some(id), Some(target)) = (attr_val(rel, "Id"), attr_val(rel, "Target"))
                    {
                        targets.insert(id.to_owned(), normalize_rel_target(target));
                    }
                }
            }
            for node in workbook_doc
                .descendants()
                .filter(|node| local_name(&node) == "sheet")
            {
                if attr_val(node, "name") != Some(name) {
                    continue;
                }
                let rid = node
                    .attributes()
                    .find(|attr| attr.name() == "id")
                    .map(|attr| attr.value());
                if let Some(rid) = rid {
                    if let Some(target) = targets.get(rid) {
                        return Ok(target.clone());
                    }
                }
            }
            Err(invalid(format!("找不到工作表: {name}")))
        }
    }
}

fn ensure_xlsx_editable(xml: &str) -> Result<Document<'_>, DocError> {
    let doc = parse(xml)?;
    if doc
        .descendants()
        .any(|node| local_name(&node) == "sheetProtection")
    {
        return Err(read_only("工作表受保护，无法编辑"));
    }
    if !doc
        .descendants()
        .any(|node| local_name(&node) == "sheetData")
    {
        return Err(unsupported("工作表缺少 sheetData"));
    }
    Ok(doc)
}

struct CellSlot {
    prefix: String,
    open_base: String,
    ext_xml: Option<String>,
    existing_formula_type: Option<String>,
}

fn assemble_cell(open_base: &str, t_attr: Option<&str>, body: &str, prefix: &str) -> String {
    let t_part = t_attr
        .map(|value| format!(" t=\"{value}\""))
        .unwrap_or_default();
    let base = open_base.trim_end();
    if body.is_empty() && t_attr.is_none() {
        format!("{base}{t_part}/>")
    } else {
        format!("{base}{t_part}>{body}</{prefix}c>")
    }
}

fn update_sheet_cell(
    xml: &str,
    col: u32,
    row: u32,
    build: impl FnOnce(&CellSlot) -> Result<String, DocError>,
) -> Result<String, DocError> {
    let doc = parse(xml)?;
    let sheet_data = doc
        .descendants()
        .find(|node| local_name(node) == "sheetData")
        .ok_or_else(|| unsupported("工作表缺少 sheetData"))?;
    let target = cell_name(col, row);
    let existing = sheet_data.descendants().find(|node| {
        local_name(node) == "c"
            && attr_val(*node, "r").is_some_and(|reference| {
                parse_cell_ref(reference).is_ok_and(|(c, r)| c == col && r == row)
            })
    });
    if let Some(node) = existing {
        let raw_node = raw(xml, node);
        let prefix = tag_prefix(raw_node);
        let without_t = remove_attr_xml(xml, node, "t");
        let (open_base, _) = tag_parts(&without_t)?;
        let ext_xml = node
            .children()
            .find(|child| local_name(child) == "extLst")
            .map(|child| raw(xml, child).to_owned());
        let formula_type = node
            .children()
            .find(|child| local_name(child) == "f")
            .and_then(|f| attr_val(f, "t").map(str::to_owned));
        let slot = CellSlot {
            prefix,
            open_base,
            ext_xml,
            existing_formula_type: formula_type,
        };
        let new_cell = build(&slot)?;
        return splice(xml, vec![(node.range().start, node.range().end, new_cell)]);
    }

    let rows: Vec<Node<'_, '_>> = sheet_data
        .children()
        .filter(|child| local_name(child) == "row")
        .collect();
    for row_node in &rows {
        let Some(r) = attr_val(*row_node, "r").and_then(|v| v.parse::<u32>().ok()) else {
            return Err(unsupported("工作表行缺少 r 属性"));
        };
        let _ = r;
    }
    let existing_row = rows.iter().find(|node| {
        attr_val(**node, "r")
            .and_then(|value| value.parse::<u32>().ok())
            .is_some_and(|r| r == row)
    });
    if let Some(row_node) = existing_row {
        let row_raw = raw(xml, *row_node);
        let row_prefix = tag_prefix(row_raw);
        let cell_prefix = row_prefix.clone();
        let slot = CellSlot {
            prefix: cell_prefix.clone(),
            open_base: format!("<{cell_prefix}c r=\"{target}\""),
            ext_xml: None,
            existing_formula_type: None,
        };
        let new_cell = build(&slot)?;
        let (row_base, row_self_closing) = tag_parts(row_raw)?;
        if row_self_closing {
            let replacement = format!("{row_base}>{new_cell}</{row_prefix}row>");
            return splice(
                xml,
                vec![(row_node.range().start, row_node.range().end, replacement)],
            );
        }
        let cells: Vec<Node<'_, '_>> = row_node
            .children()
            .filter(|child| local_name(child) == "c")
            .collect();
        let mut position = None;
        for cell in &cells {
            let Some(reference) = attr_val(*cell, "r") else {
                return Err(unsupported("单元格缺少 r 属性"));
            };
            let (cell_col, _) = parse_cell_ref(reference)?;
            if cell_col > col {
                position = Some(cell.range().start);
                break;
            }
        }
        let position = match position {
            Some(position) => position,
            None => close_tag_start(xml, *row_node, "row", &row_prefix)?,
        };
        return splice(xml, vec![(position, position, new_cell)]);
    }

    let sd_raw = raw(xml, sheet_data);
    let sd_prefix = tag_prefix(sd_raw);
    let (sd_base, sd_self_closing) = tag_parts(sd_raw)?;
    let cell_prefix = sd_prefix.clone();
    let slot = CellSlot {
        prefix: cell_prefix.clone(),
        open_base: format!("<{cell_prefix}c r=\"{target}\""),
        ext_xml: None,
        existing_formula_type: None,
    };
    let new_cell = build(&slot)?;
    let new_row = format!("<{sd_prefix}row r=\"{row}\">{new_cell}</{sd_prefix}row>");
    if sd_self_closing {
        let replacement = format!("{sd_base}>{new_row}</{sd_prefix}sheetData>");
        return splice(
            xml,
            vec![(
                sheet_data.range().start,
                sheet_data.range().end,
                replacement,
            )],
        );
    }
    let mut position = None;
    for row_node in &rows {
        let r = attr_val(*row_node, "r")
            .and_then(|value| value.parse::<u32>().ok())
            .ok_or_else(|| unsupported("工作表行缺少 r 属性"))?;
        if r > row {
            position = Some(row_node.range().start);
            break;
        }
    }
    let position = match position {
        Some(position) => position,
        None => close_tag_start(xml, sheet_data, "sheetData", &sd_prefix)?,
    };
    splice(xml, vec![(position, position, new_row)])
}

fn parse_dimension_ref(reference: &str) -> Option<(u32, u32, u32, u32)> {
    let mut parts = reference.split(':');
    let first = parts.next()?.trim();
    let second = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (c1, r1) = parse_cell_ref(first).ok()?;
    let (c2, r2) = match second {
        Some(second) => parse_cell_ref(second.trim()).ok()?,
        None => (c1, r1),
    };
    Some((c1.min(c2), r1.min(r2), c1.max(c2), r1.max(r2)))
}

fn update_dimension(xml: &str, col: u32, row: u32) -> Result<String, DocError> {
    let doc = parse(xml)?;
    let root = doc.root_element();
    let root_prefix = tag_prefix(raw(xml, root));
    let dimension = doc
        .descendants()
        .find(|node| local_name(node) == "dimension");
    if let Some(dimension) = dimension {
        let reference = attr_val(dimension, "ref").unwrap_or("A1");
        let (c1, r1, c2, r2) = parse_dimension_ref(reference).unwrap_or((col, row, col, row));
        let min_col = c1.min(col);
        let min_row = r1.min(row);
        let max_col = c2.max(col);
        let max_row = r2.max(row);
        let updated = if min_col == max_col && min_row == max_row {
            cell_name(min_col, min_row)
        } else {
            format!(
                "{}:{}",
                cell_name(min_col, min_row),
                cell_name(max_col, max_row)
            )
        };
        if updated == reference {
            return Ok(xml.to_owned());
        }
        if let Some(attr) = dimension.attributes().find(|attr| attr.name() == "ref") {
            return splice(
                xml,
                vec![(
                    attr.range().start,
                    attr.range().end,
                    format!("ref=\"{updated}\""),
                )],
            );
        }
        let raw_dim = raw(xml, dimension);
        let (base, self_closing) = tag_parts(raw_dim)?;
        let replacement = if self_closing {
            format!("{base} ref=\"{updated}\"/>")
        } else {
            let end = open_tag_end(raw_dim)?;
            let head = raw_dim[..end].strip_suffix('>').unwrap_or(&raw_dim[..end]);
            format!("{head} ref=\"{updated}\">{}", &raw_dim[end..])
        };
        return splice(
            xml,
            vec![(dimension.range().start, dimension.range().end, replacement)],
        );
    }
    let candidates = ["sheetViews", "sheetFormatPr", "cols", "sheetData"];
    let mut position = None;
    for candidate in candidates {
        if let Some(node) = root.children().find(|child| local_name(child) == candidate) {
            position = Some(node.range().start);
            break;
        }
    }
    let position = match position {
        Some(position) => position,
        None => close_tag_start(xml, root, local_name(&root), &root_prefix)?,
    };
    let new_dimension = format!("<{root_prefix}dimension ref=\"{}\"/>", cell_name(col, row));
    splice(xml, vec![(position, position, new_dimension)])
}

fn xlsx_set_cell(
    bytes: &[u8],
    sheet: &SheetRef,
    cell: &str,
    value: &CellValue,
) -> Result<Vec<u8>, DocError> {
    let (col, row) = parse_cell_ref(cell)?;
    if let CellValue::String(text) = value {
        validate_text(text, true)?;
    }
    let part = resolve_sheet_part(bytes, sheet)?;
    let mut budget = MAX_XML_BUDGET;
    let xml = read_required(bytes, &part, &mut budget)?;
    ensure_xlsx_editable(&xml)?;
    let updated = update_sheet_cell(&xml, col, row, |slot| {
        let prefix = &slot.prefix;
        let ext = slot.ext_xml.as_deref().unwrap_or("");
        match value {
            CellValue::String(text) if text.is_empty() => {
                Ok(assemble_cell(&slot.open_base, None, ext, prefix))
            }
            CellValue::String(text) => {
                let body = format!(
                    "<{prefix}is><{prefix}t xml:space=\"preserve\">{}</{prefix}t></{prefix}is>{ext}",
                    escape_text(text)
                );
                Ok(assemble_cell(
                    &slot.open_base,
                    Some("inlineStr"),
                    &body,
                    prefix,
                ))
            }
            CellValue::Number(number) => {
                let body = format!("<{prefix}v>{number}</{prefix}v>{ext}");
                Ok(assemble_cell(&slot.open_base, None, &body, prefix))
            }
            CellValue::Bool(flag) => {
                let body = format!(
                    "<{prefix}v>{}</{prefix}v>{ext}",
                    if *flag { "1" } else { "0" }
                );
                Ok(assemble_cell(&slot.open_base, Some("b"), &body, prefix))
            }
        }
    })?;
    let updated = update_dimension(&updated, col, row)?;
    let mut changed = HashMap::new();
    changed.insert(part, updated);
    rewrite_zip(bytes, &changed)
}

fn set_full_calc_on_load(xml: &str) -> Result<String, DocError> {
    let doc = parse(xml)?;
    let root = doc.root_element();
    let wb_prefix = tag_prefix(raw(xml, root));
    if let Some(calc) = doc.descendants().find(|node| local_name(node) == "calcPr") {
        let without_attr = remove_attr_xml(xml, calc, "fullCalcOnLoad");
        let (base, self_closing) = tag_parts(&without_attr)?;
        let end = open_tag_end(&without_attr)?;
        let tail = &without_attr[end..];
        let replacement = if self_closing {
            format!("{base} fullCalcOnLoad=\"1\"/>")
        } else {
            format!("{base} fullCalcOnLoad=\"1\">{tail}")
        };
        return splice(
            xml,
            vec![(calc.range().start, calc.range().end, replacement)],
        );
    }
    let later = [
        "oleSize",
        "customWorkbookViews",
        "pivotCaches",
        "smartTagPr",
        "smartTagTypes",
        "webPublishing",
        "fileRecoveryPr",
        "webPublishObjects",
        "extLst",
    ];
    let mut position = None;
    for child in root.children().filter(|child| child.is_element()) {
        if later.contains(&local_name(&child)) {
            position = Some(child.range().start);
            break;
        }
    }
    let position = match position {
        Some(position) => position,
        None => close_tag_start(xml, root, local_name(&root), &wb_prefix)?,
    };
    let new_calc = format!("<{wb_prefix}calcPr fullCalcOnLoad=\"1\"/>");
    splice(xml, vec![(position, position, new_calc)])
}

fn xlsx_set_formula(
    bytes: &[u8],
    sheet: &SheetRef,
    cell: &str,
    formula: &str,
) -> Result<Vec<u8>, DocError> {
    let (col, row) = parse_cell_ref(cell)?;
    let formula = normalize_formula(formula)?;
    let part = resolve_sheet_part(bytes, sheet)?;
    let mut budget = MAX_XML_BUDGET;
    let xml = read_required(bytes, &part, &mut budget)?;
    ensure_xlsx_editable(&xml)?;
    let updated = update_sheet_cell(&xml, col, row, |slot| {
        if let Some(formula_type) = slot.existing_formula_type.as_deref() {
            if matches!(formula_type, "shared" | "array" | "dataTable") {
                return Err(unsupported(format!("不支持修改 {formula_type} 公式单元格")));
            }
        }
        let prefix = &slot.prefix;
        let ext = slot.ext_xml.as_deref().unwrap_or("");
        let body = format!("<{prefix}f>{}</{prefix}f>{ext}", escape_text(&formula));
        Ok(assemble_cell(&slot.open_base, None, &body, prefix))
    })?;
    let updated = update_dimension(&updated, col, row)?;
    let mut changed = HashMap::new();
    changed.insert(part, updated);
    if let Some(workbook) = read_part(bytes, "xl/workbook.xml", &mut budget)? {
        let workbook = set_full_calc_on_load(&workbook)?;
        changed.insert("xl/workbook.xml".to_owned(), workbook);
    }
    rewrite_zip(bytes, &changed)
}

// ---------- DOCX ----------

fn docx_paragraph_nodes<'a, 'input>(doc: &'a Document<'input>) -> Vec<Node<'a, 'input>> {
    doc.descendants()
        .filter(super::office::docx_paragraph)
        .collect()
}

fn find_docx_paragraph<'a, 'input>(
    doc: &'a Document<'input>,
    block_id: &str,
) -> Result<Node<'a, 'input>, DocError> {
    let nodes = docx_paragraph_nodes(doc);
    let ids = docx_block_ids(doc);
    if let Some(position) = ids.iter().position(|(_, id)| id == block_id) {
        if let Some(node) = nodes.get(position) {
            return Ok(*node);
        }
    }
    if let Some(position) = ids
        .iter()
        .position(|(_, id)| id.eq_ignore_ascii_case(block_id))
    {
        if let Some(node) = nodes.get(position) {
            return Ok(*node);
        }
    }
    if let Ok(index) = block_id.parse::<usize>() {
        if let Some(node) = nodes.get(index) {
            return Ok(*node);
        }
    }
    Err(invalid(format!("段落不存在: {block_id}")))
}

fn docx_mutable_parent(node: Node<'_, '_>) -> Result<(), DocError> {
    let parent = node
        .parent()
        .map(|parent| local_name(&parent))
        .unwrap_or("");
    match parent {
        "body" | "tc" | "sdtContent" | "txbxContent" | "hdr" | "ftr" => Ok(()),
        other => Err(unsupported(format!("不支持在该结构中编辑段落 ({other})"))),
    }
}

fn docx_prefixes(xml: &str, node: Node<'_, '_>) -> Result<(String, String), DocError> {
    let element = tag_prefix(raw(xml, node));
    let attr = match ns_prefix_for_attr(node, W_NS) {
        Ok(prefix) => prefix,
        Err(_) if !element.is_empty() => element.clone(),
        Err(error) => return Err(error),
    };
    Ok((element, attr))
}

fn build_docx_paragraph(
    prefix: &str,
    attr_prefix: &str,
    style: Option<&str>,
    text: &str,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("<{prefix}p>"));
    if let Some(style) = style {
        if !style.eq_ignore_ascii_case("Normal") {
            out.push_str(&format!(
                "<{prefix}pPr><{prefix}pStyle {attr_prefix}val=\"{}\"/></{prefix}pPr>",
                escape_attr(style)
            ));
        }
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if !normalized.is_empty() {
        out.push_str(&format!("<{prefix}r>"));
        for (index, line) in normalized.split('\n').enumerate() {
            if index > 0 {
                out.push_str(&format!("<{prefix}br/>"));
            }
            out.push_str(&format!(
                "<{prefix}t xml:space=\"preserve\">{}</{prefix}t>",
                escape_text(line)
            ));
        }
        out.push_str(&format!("</{prefix}r>"));
    }
    out.push_str(&format!("</{prefix}p>"));
    out
}

fn docx_insert_paragraph(
    bytes: &[u8],
    after_block_id: Option<&str>,
    before_block_id: Option<&str>,
    text: &str,
    style: Option<&str>,
) -> Result<Vec<u8>, DocError> {
    validate_text(text, true)?;
    let style = style.map(validate_style).transpose()?;
    let target_id = match (after_block_id, before_block_id) {
        (Some(after), None) => Some((after, true)),
        (None, Some(before)) => Some((before, false)),
        (Some(_), Some(_)) => {
            return Err(invalid(
                "insert_paragraph 不能同时指定 after_block_id 和 before_block_id",
            ));
        }
        (None, None) => {
            return Err(invalid(
                "insert_paragraph 需要 after_block_id 或 before_block_id",
            ));
        }
    };
    let Some((target_id, after)) = target_id else {
        return Err(invalid(
            "insert_paragraph 需要 after_block_id 或 before_block_id",
        ));
    };
    let mut budget = MAX_XML_BUDGET;
    let xml = read_required(bytes, "word/document.xml", &mut budget)?;
    let doc = parse(&xml)?;
    let target = find_docx_paragraph(&doc, target_id)?;
    docx_mutable_parent(target)?;
    let (prefix, attr_prefix) = docx_prefixes(&xml, target)?;
    let paragraph = build_docx_paragraph(&prefix, &attr_prefix, style.as_deref(), text);
    let position = if after {
        target.range().end
    } else {
        target.range().start
    };
    let updated = splice(&xml, vec![(position, position, paragraph)])?;
    let mut changed = HashMap::new();
    changed.insert("word/document.xml".to_owned(), updated);
    rewrite_zip(bytes, &changed)
}

fn docx_delete_paragraph(bytes: &[u8], block_id: &str) -> Result<Vec<u8>, DocError> {
    let mut budget = MAX_XML_BUDGET;
    let xml = read_required(bytes, "word/document.xml", &mut budget)?;
    let doc = parse(&xml)?;
    let target = find_docx_paragraph(&doc, block_id)?;
    docx_mutable_parent(target)?;
    if target
        .descendants()
        .any(|node| local_name(&node) == "sectPr")
    {
        return Err(invalid("不能删除包含分节符（sectPr）的段落"));
    }
    let parent = target.parent().ok_or_else(|| invalid("段落缺少父元素"))?;
    match local_name(&parent) {
        "tc" => {
            let paragraphs = parent
                .children()
                .filter(|child| local_name(child) == "p")
                .count();
            if paragraphs <= 1 {
                return Err(invalid("表格单元格至少需要一个段落"));
            }
        }
        "body" => {
            let blocks = parent
                .children()
                .filter(|child| matches!(local_name(child), "p" | "tbl" | "sdt"))
                .count();
            if blocks <= 1 {
                return Err(invalid("不能删除文档最后一个段落"));
            }
        }
        _ => {}
    }
    let updated = splice(
        &xml,
        vec![(target.range().start, target.range().end, String::new())],
    )?;
    let mut changed = HashMap::new();
    changed.insert("word/document.xml".to_owned(), updated);
    rewrite_zip(bytes, &changed)
}

fn docx_set_paragraph_style(
    bytes: &[u8],
    block_id: &str,
    style: &str,
) -> Result<Vec<u8>, DocError> {
    let style = validate_style(style)?;
    let mut budget = MAX_XML_BUDGET;
    let xml = read_required(bytes, "word/document.xml", &mut budget)?;
    let doc = parse(&xml)?;
    let target = find_docx_paragraph(&doc, block_id)?;
    docx_mutable_parent(target)?;
    let (prefix, attr_prefix) = docx_prefixes(&xml, target)?;
    let edit = if let Some(ppr) = target.children().find(|child| local_name(child) == "pPr") {
        if let Some(pstyle) = ppr.children().find(|child| local_name(child) == "pStyle") {
            let pstyle_prefix = tag_prefix(raw(&xml, pstyle));
            (
                pstyle.range().start,
                pstyle.range().end,
                format!(
                    "<{pstyle_prefix}pStyle {attr_prefix}val=\"{}\"/>",
                    escape_attr(&style)
                ),
            )
        } else {
            let raw_ppr = raw(&xml, ppr);
            let (base, self_closing) = tag_parts(raw_ppr)?;
            if self_closing {
                (
                    ppr.range().start,
                    ppr.range().end,
                    format!(
                        "{base}><{prefix}pStyle {attr_prefix}val=\"{}\"/></{prefix}pPr>",
                        escape_attr(&style)
                    ),
                )
            } else {
                let end = open_tag_end(raw_ppr)?;
                let position = ppr.range().start + end;
                (
                    position,
                    position,
                    format!(
                        "<{prefix}pStyle {attr_prefix}val=\"{}\"/>",
                        escape_attr(&style)
                    ),
                )
            }
        }
    } else {
        let raw_target = raw(&xml, target);
        let end = open_tag_end(raw_target)?;
        let position = target.range().start + end;
        (
            position,
            position,
            format!(
                "<{prefix}pPr><{prefix}pStyle {attr_prefix}val=\"{}\"/></{prefix}pPr>",
                escape_attr(&style)
            ),
        )
    };
    let updated = splice(&xml, vec![edit])?;
    let mut changed = HashMap::new();
    changed.insert("word/document.xml".to_owned(), updated);
    rewrite_zip(bytes, &changed)
}

fn rpr_rank(name: &str) -> usize {
    const ORDER: &[&str] = &[
        "rStyle",
        "rFonts",
        "b",
        "bCs",
        "i",
        "iCs",
        "caps",
        "smallCaps",
        "strike",
        "dstrike",
        "outline",
        "shadow",
        "emboss",
        "imprint",
        "noProof",
        "snapToGrid",
        "vanish",
        "webHidden",
        "color",
        "spacing",
        "w",
        "kern",
        "position",
        "sz",
        "szCs",
        "highlight",
        "u",
        "effect",
        "bdr",
        "shd",
        "fitText",
        "vertAlign",
        "rtl",
        "cs",
        "em",
        "lang",
        "eastAsianLayout",
        "specVanish",
        "oMath",
    ];
    ORDER
        .iter()
        .position(|candidate| *candidate == name)
        .unwrap_or(ORDER.len())
}

struct RunFormatSpec {
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<UnderlineChange>,
    color: Option<String>,
}

fn updated_rpr_children(
    children: Vec<(String, String)>,
    spec: &RunFormatSpec,
    element_prefix: &str,
    attr_prefix: &str,
) -> Vec<(usize, String, String)> {
    let mut entries: Vec<(String, String, String)> = children
        .into_iter()
        .map(|(name, xml)| (name, xml, String::new()))
        .collect();
    let mut set_or_remove = |name: &str, value: Option<String>, remove: bool| {
        let existing = entries.iter().position(|(child, _, _)| child == name);
        match (value, remove) {
            (Some(xml), _) => {
                if let Some(index) = existing {
                    entries[index].1 = xml;
                } else {
                    entries.push((name.to_owned(), xml, String::new()));
                }
            }
            (None, true) => {
                if let Some(index) = existing {
                    entries.remove(index);
                }
            }
            (None, false) => {}
        }
    };
    match spec.bold {
        Some(true) => set_or_remove("b", Some(format!("<{element_prefix}b/>")), false),
        Some(false) => set_or_remove("b", None, true),
        None => {}
    }
    match spec.italic {
        Some(true) => set_or_remove("i", Some(format!("<{element_prefix}i/>")), false),
        Some(false) => set_or_remove("i", None, true),
        None => {}
    }
    match &spec.color {
        Some(color) => set_or_remove(
            "color",
            Some(format!(
                "<{element_prefix}color {attr_prefix}val=\"{}\"/>",
                escape_attr(color)
            )),
            false,
        ),
        None => {}
    }
    match &spec.underline {
        Some(UnderlineChange::Set(style)) => set_or_remove(
            "u",
            Some(format!(
                "<{element_prefix}u {attr_prefix}val=\"{}\"/>",
                escape_attr(style)
            )),
            false,
        ),
        Some(UnderlineChange::Remove) => set_or_remove("u", None, true),
        None => {}
    }
    let mut out: Vec<(usize, String, String)> = entries
        .into_iter()
        .map(|(name, xml, _)| (rpr_rank(&name), name, xml))
        .collect();
    out.sort_by_key(|(rank, _, _)| *rank);
    out
}

fn docx_set_run_format(
    bytes: &[u8],
    block_id: &str,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<&Underline>,
    color: Option<&str>,
) -> Result<Vec<u8>, DocError> {
    if bold.is_none() && italic.is_none() && underline.is_none() && color.is_none() {
        return Err(invalid("set_run_format 至少需要指定一个格式属性"));
    }
    let color = color.map(normalize_color).transpose()?;
    let underline = underline.map(underline_change).transpose()?;
    let spec = RunFormatSpec {
        bold,
        italic,
        underline,
        color,
    };
    let mut budget = MAX_XML_BUDGET;
    let xml = read_required(bytes, "word/document.xml", &mut budget)?;
    let doc = parse(&xml)?;
    let target = find_docx_paragraph(&doc, block_id)?;
    docx_mutable_parent(target)?;
    let (_, attr_prefix) = docx_prefixes(&xml, target)?;
    let target_start = target.range().start;
    let runs: Vec<Node<'_, '_>> = target
        .descendants()
        .filter(|node| {
            local_name(node) == "r"
                && node
                    .ancestors()
                    .skip(1)
                    .find(|ancestor| local_name(ancestor) == "p")
                    .is_some_and(|paragraph| paragraph.range().start == target_start)
                && node.descendants().any(|child| local_name(&child) == "t")
        })
        .collect();
    if runs.is_empty() {
        return Err(invalid("段落没有可格式化的文本 run"));
    }
    let mut edits = Vec::new();
    for run in runs {
        let run_raw = raw(&xml, run);
        let run_prefix = tag_prefix(run_raw);
        let rpr = run.children().find(|child| local_name(child) == "rPr");
        let (element_prefix, existing_rpr) = match rpr {
            Some(rpr) => {
                let rpr_raw = raw(&xml, rpr);
                let rpr_prefix = tag_prefix(rpr_raw);
                let element = if rpr_prefix.is_empty() {
                    run_prefix.clone()
                } else {
                    rpr_prefix
                };
                let children: Vec<(String, String)> = rpr
                    .children()
                    .filter(|child| child.is_element())
                    .map(|child| (local_name(&child).to_owned(), raw(&xml, child).to_owned()))
                    .collect();
                (element, Some((rpr, children)))
            }
            None => (run_prefix.clone(), None),
        };
        let children = existing_rpr
            .as_ref()
            .map(|(_, children)| children.clone())
            .unwrap_or_default();
        let updated = updated_rpr_children(children, &spec, &element_prefix, &attr_prefix);
        let body: String = updated.into_iter().map(|(_, _, xml)| xml).collect();
        match (&existing_rpr, body.is_empty()) {
            (Some((rpr, _)), true) => {
                edits.push((rpr.range().start, rpr.range().end, String::new()));
            }
            (Some((rpr, _)), false) => {
                edits.push((
                    rpr.range().start,
                    rpr.range().end,
                    format!("<{element_prefix}rPr>{body}</{element_prefix}rPr>"),
                ));
            }
            (None, false) => {
                let end = open_tag_end(run_raw)?;
                let position = run.range().start + end;
                edits.push((
                    position,
                    position,
                    format!("<{element_prefix}rPr>{body}</{element_prefix}rPr>"),
                ));
            }
            (None, true) => {}
        }
    }
    let updated = splice(&xml, edits)?;
    let mut changed = HashMap::new();
    changed.insert("word/document.xml".to_owned(), updated);
    rewrite_zip(bytes, &changed)
}

fn docx_set_table_cell(
    bytes: &[u8],
    table: usize,
    row: usize,
    col: usize,
    text: &str,
) -> Result<Vec<u8>, DocError> {
    validate_text(text, true)?;
    let mut budget = MAX_XML_BUDGET;
    let xml = read_required(bytes, "word/document.xml", &mut budget)?;
    let doc = parse(&xml)?;
    let tables: Vec<Node<'_, '_>> = doc
        .descendants()
        .filter(|node| local_name(node) == "tbl")
        .collect();
    let table_node = tables
        .get(table)
        .copied()
        .ok_or_else(|| invalid(format!("表格不存在: {table}")))?;
    let rows: Vec<Node<'_, '_>> = table_node
        .children()
        .filter(|child| local_name(child) == "tr")
        .collect();
    let row_node = rows
        .get(row)
        .copied()
        .ok_or_else(|| invalid(format!("表格行不存在: {row}")))?;
    let cells: Vec<Node<'_, '_>> = row_node
        .children()
        .filter(|child| local_name(child) == "tc")
        .collect();
    let cell_node = cells
        .get(col)
        .copied()
        .ok_or_else(|| invalid(format!("表格单元格不存在: {col}")))?;
    let paragraphs: Vec<Node<'_, '_>> = cell_node
        .children()
        .filter(|child| local_name(child) == "p")
        .collect();
    let edit = if let Some(first) = paragraphs.first().copied() {
        let prefix = tag_prefix(raw(&xml, first));
        let first_raw = raw(&xml, first);
        let (open_base, _) = tag_parts(first_raw)?;
        let ppr = first
            .children()
            .find(|child| local_name(child) == "pPr")
            .map(|child| raw(&xml, child).to_owned())
            .unwrap_or_default();
        let rpr = first
            .descendants()
            .find(|node| local_name(node) == "r")
            .and_then(|run| {
                run.children()
                    .find(|child| local_name(child) == "rPr")
                    .map(|child| raw(&xml, child).to_owned())
            })
            .unwrap_or_default();
        let mut paragraph = format!("{open_base}>{ppr}");
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        if !normalized.is_empty() {
            paragraph.push_str(&format!("<{prefix}r>{rpr}"));
            for (index, line) in normalized.split('\n').enumerate() {
                if index > 0 {
                    paragraph.push_str(&format!("<{prefix}br/>"));
                }
                paragraph.push_str(&format!(
                    "<{prefix}t xml:space=\"preserve\">{}</{prefix}t>",
                    escape_text(line)
                ));
            }
            paragraph.push_str(&format!("</{prefix}r>"));
        }
        paragraph.push_str(&format!("</{prefix}p>"));
        let start = first.range().start;
        let end = paragraphs
            .last()
            .map(|last| last.range().end)
            .unwrap_or(first.range().end);
        (start, end, paragraph)
    } else {
        let prefix = tag_prefix(raw(&xml, cell_node));
        let paragraph = build_docx_paragraph(&prefix, &prefix, None, text);
        let position = close_tag_start(&xml, cell_node, "tc", &prefix)?;
        (position, position, paragraph)
    };
    let updated = splice(&xml, vec![edit])?;
    let mut changed = HashMap::new();
    changed.insert("word/document.xml".to_owned(), updated);
    rewrite_zip(bytes, &changed)
}

fn docx_apply(bytes: &[u8], kind: &DocOpKind) -> Result<Vec<u8>, DocError> {
    match kind {
        DocOpKind::InsertParagraph {
            after_block_id,
            before_block_id,
            text,
            style,
        } => docx_insert_paragraph(
            bytes,
            after_block_id.as_deref(),
            before_block_id.as_deref(),
            text,
            style.as_deref(),
        ),
        DocOpKind::DeleteParagraph { block_id } => docx_delete_paragraph(bytes, block_id),
        DocOpKind::SetParagraphStyle { block_id, style } => {
            docx_set_paragraph_style(bytes, block_id, style)
        }
        DocOpKind::SetRunFormat {
            block_id,
            bold,
            italic,
            underline,
            color,
        } => docx_set_run_format(
            bytes,
            block_id,
            *bold,
            *italic,
            underline.as_ref(),
            color.as_deref(),
        ),
        DocOpKind::SetTableCell {
            table,
            row,
            col,
            text,
        } => docx_set_table_cell(bytes, *table, *row, *col, text),
        _ => Err(invalid("不是 docx 操作")),
    }
}

// ---------- PPTX ----------

fn pptx_bounds(bytes: &[u8], kind: &DocOpKind) -> Result<Vec<u8>, DocError> {
    let DocOpKind::SetShapeBounds {
        slide,
        shape_id,
        x,
        y,
        cx,
        cy,
    } = *kind
    else {
        return Err(invalid("缺少形状位置"));
    };
    if slide == 0
        || cx <= 0
        || cy <= 0
        || [x, y, cx, cy]
            .iter()
            .any(|v| v.unsigned_abs() > 100_000_000)
    {
        return Err(invalid("形状坐标超出范围"));
    }
    let part = format!("ppt/slides/slide{slide}.xml");
    let mut budget = MAX_XML_BUDGET;
    let xml = read_part(bytes, &part, &mut budget)?.ok_or_else(|| invalid("幻灯片不存在"))?;
    let doc = parse(&xml)?;
    let mut matches = doc.descendants().filter(|n| {
        local_name(n) == "cNvPr"
            && n.attribute("id").and_then(|v| v.parse::<u32>().ok()) == Some(shape_id)
    });
    let shape = matches
        .next()
        .and_then(|n| n.parent_element()?.parent_element())
        .ok_or_else(|| invalid("形状不存在"))?;
    if matches.next().is_some()
        || !matches!(local_name(&shape), "sp" | "pic")
        || !shape
            .parent_element()
            .is_some_and(|p| local_name(&p) == "spTree")
        || shape.descendants().any(|n| {
            ["noMove", "noResize"]
                .iter()
                .any(|a| matches!(n.attribute(*a), Some("1" | "true")))
        })
    {
        return Err(unsupported("不能移动组合、锁定或不唯一的形状"));
    }
    let transform = shape
        .children()
        .find(|n| local_name(n) == "spPr")
        .and_then(|sp| sp.children().find(|n| local_name(n) == "xfrm"))
        .ok_or_else(|| unsupported("无法修改继承的布局"))?;
    let mut patches = Vec::new();
    for (tag, attrs) in [
        ("off", [("x", x), ("y", y)]),
        ("ext", [("cx", cx), ("cy", cy)]),
    ] {
        let node = transform
            .children()
            .find(|n| local_name(n) == tag)
            .ok_or_else(|| unsupported("形状缺少位置"))?;
        for (name, value) in attrs {
            let attr = node
                .attribute_node(name)
                .ok_or_else(|| invalid("形状坐标不完整"))?;
            patches.push((attr.range_value(), value.to_string()));
        }
    }
    patches.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut out = xml.clone();
    for (range, value) in patches {
        out.replace_range(range, &value);
    }
    rewrite_zip(bytes, &HashMap::from([(part, out)]))
}

fn pptx_set_shape_text(bytes: &[u8], kind: &DocOpKind) -> Result<Vec<u8>, DocError> {
    let DocOpKind::SetShapeText {
        slide,
        shape,
        shape_id,
        text,
        ..
    } = kind
    else {
        return Err(invalid("不是 pptx 操作"));
    };
    if *slide == 0 {
        return Err(invalid("幻灯片序号必须从 1 开始"));
    }
    if shape.is_none() && shape_id.is_none() {
        return Err(invalid("set_shape_text 需要 shape 或 shape_id"));
    }
    validate_text(text, true)?;
    let part = format!("ppt/slides/slide{slide}.xml");
    let mut budget = MAX_XML_BUDGET;
    let xml = read_part(bytes, &part, &mut budget)?
        .ok_or_else(|| invalid(format!("幻灯片不存在: {slide}")))?;
    let doc = parse(&xml)?;
    let mut target = None;
    for candidate in doc
        .descendants()
        .filter(|node| matches!(local_name(node), "sp" | "cxnSp"))
    {
        let Some(props) = candidate
            .descendants()
            .find(|node| local_name(node) == "cNvPr")
        else {
            continue;
        };
        let name_matches = shape
            .as_deref()
            .is_some_and(|name| attr_val(props, "name") == Some(name));
        let id_matches = shape_id.is_some_and(|id| {
            attr_val(props, "id").and_then(|v| v.parse::<u32>().ok()) == Some(id)
        });
        let matches = match (shape.as_deref(), *shape_id) {
            (Some(_), Some(_)) => name_matches && id_matches,
            (Some(_), None) => name_matches,
            (None, Some(_)) => id_matches,
            (None, None) => false,
        };
        if matches {
            if target.is_some() {
                return Err(invalid("形状定位不唯一"));
            }
            target = Some(candidate);
        }
    }
    let target = target.ok_or_else(|| invalid("形状不存在"))?;
    let tx_body = target
        .children()
        .find(|child| local_name(child) == "txBody")
        .ok_or_else(|| unsupported("形状不支持文本编辑（缺少 txBody）"))?;
    let tx_raw = raw(&xml, tx_body);
    let tx_prefix = tag_prefix(tx_raw);
    let paragraphs: Vec<Node<'_, '_>> = tx_body
        .children()
        .filter(|child| local_name(child) == "p")
        .collect();
    // DrawingML paragraph/run/text elements live in the a: namespace, not the
    // presentation p: namespace used by txBody itself.
    let drawing_prefix = match paragraphs.first() {
        Some(paragraph) => tag_prefix(raw(&xml, *paragraph)),
        None => match tx_body.lookup_prefix(A_NS) {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}:"),
            Some(_) => String::new(),
            None => return Err(unsupported("幻灯片缺少 DrawingML 命名空间")),
        },
    };
    let template_ppr = paragraphs
        .first()
        .and_then(|paragraph| {
            paragraph
                .children()
                .find(|child| local_name(child) == "pPr")
                .map(|child| raw(&xml, child).to_owned())
        })
        .unwrap_or_default();
    let template_rpr = paragraphs
        .first()
        .and_then(|paragraph| {
            paragraph
                .children()
                .find(|child| local_name(child) == "r")
                .and_then(|run| {
                    run.children()
                        .find(|child| local_name(child) == "rPr")
                        .map(|child| raw(&xml, child).to_owned())
                })
        })
        .unwrap_or_default();
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    // A scalar replacement must not silently flatten fields or rich text.
    if tx_body.descendants().any(|n| {
        matches!(
            local_name(&n),
            "fld" | "br" | "hlinkClick" | "hlinkMouseOver"
        )
    }) || paragraphs
        .iter()
        .any(|p| p.children().filter(|n| local_name(n) == "r").count() > 1)
    {
        return Err(unsupported(
            "此文本框含混合格式、换行符或链接，请在外部应用中编辑",
        ));
    }
    // Preserve each paragraph's own formatting, language and endParaRPr on simple edits.
    let texts: Vec<_> = paragraphs
        .iter()
        .filter_map(|p| {
            p.descendants()
                .find(|n| local_name(n) == "t")?
                .first_child()
                .filter(|n| n.is_text())
        })
        .collect();
    if texts.len() == paragraphs.len() && normalized.split('\n').count() == texts.len() {
        let changes = texts
            .iter()
            .zip(normalized.split('\n'))
            .map(|(node, line)| (node.range().start, node.range().end, escape_text(line)))
            .collect();
        return rewrite_zip(bytes, &HashMap::from([(part, splice(&xml, changes)?)]));
    }
    let mut new_paragraphs = String::new();
    for line in normalized.split('\n') {
        if line.is_empty() {
            new_paragraphs.push_str(&format!(
                "<{drawing_prefix}p>{template_ppr}</{drawing_prefix}p>"
            ));
        } else {
            new_paragraphs.push_str(&format!(
                "<{drawing_prefix}p>{template_ppr}<{drawing_prefix}r>{template_rpr}<{drawing_prefix}t xml:space=\"preserve\">{}</{drawing_prefix}t></{drawing_prefix}r></{drawing_prefix}p>",
                escape_text(line)
            ));
        }
    }
    let updated = if let (Some(first), Some(last)) = (paragraphs.first(), paragraphs.last()) {
        splice(
            &xml,
            vec![(first.range().start, last.range().end, new_paragraphs)],
        )?
    } else {
        let (base, self_closing) = tag_parts(tx_raw)?;
        if self_closing {
            let replacement = format!("{base}>{new_paragraphs}</{tx_prefix}txBody>");
            splice(
                &xml,
                vec![(tx_body.range().start, tx_body.range().end, replacement)],
            )?
        } else {
            let position = close_tag_start(&xml, tx_body, "txBody", &tx_prefix)?;
            splice(&xml, vec![(position, position, new_paragraphs)])?
        }
    };
    let mut changed = HashMap::new();
    changed.insert(part, updated);
    rewrite_zip(bytes, &changed)
}
