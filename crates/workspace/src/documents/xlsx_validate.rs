//! P3 Excel: independent Rust validation of an xlsx-gateway candidate.
//!
//! The restricted Node engine (xlsx.cjs over the pinned GenOffice
//! xlsx-gateway) only produces candidate bytes. Rust re-opens both packages,
//! compares every ZIP entry, derives its OWN allow-list from the requested
//! operations (never trusting the engine's `touchedEntries`), checks that
//! unselected cells kept their content, and extracts the formula/state
//! metadata attached to the candidate for the UI.

use super::{CellEdit, CellStyle, CellValue, DocError, DocOp, DocOpKind, SheetRef};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

/// Raw (unnormalised) per-entry digest map of a ZIP package.
pub fn entry_digests(bytes: &[u8]) -> Result<BTreeMap<String, String>, DocError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| DocError::InvalidInput("原文件不是有效的 Office 压缩包".into()))?;
    let mut map = BTreeMap::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| DocError::InvalidInput(format!("无法读取压缩包条目: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        let mut body = Vec::new();
        entry
            .read_to_end(&mut body)
            .map_err(|e| DocError::InvalidInput(format!("无法读取压缩包条目 {name}: {e}")))?;
        map.insert(name, super::txn::hex_digest(&body));
    }
    Ok(map)
}

/// One cell addressed by 1-based row/column (0-based conversion happens once,
/// at the engine boundary).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellPos {
    pub row: u32,
    pub col: u32,
}

pub fn parse_a1(cell: &str) -> Result<CellPos, DocError> {
    let text = cell.trim().to_ascii_uppercase();
    let mut chars = text.chars().peekable();
    if chars.peek() == Some(&'$') {
        chars.next();
    }
    let mut col: u32 = 0;
    let mut letters = 0usize;
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_alphabetic() {
            col = col
                .checked_mul(26)
                .and_then(|c| c.checked_add(ch as u32 - 'A' as u32 + 1))
                .ok_or_else(|| DocError::InvalidInput(format!("无效的单元格地址: {cell}")))?;
            letters += 1;
            chars.next();
        } else {
            break;
        }
    }
    if letters == 0 || letters > 3 || col == 0 || col > 16_384 {
        return Err(DocError::InvalidInput(format!("无效的单元格地址: {cell}")));
    }
    if chars.peek() == Some(&'$') {
        chars.next();
    }
    let mut row: u32 = 0;
    let mut digits = 0usize;
    for ch in chars {
        if !ch.is_ascii_digit() {
            return Err(DocError::InvalidInput(format!("无效的单元格地址: {cell}")));
        }
        row = row
            .checked_mul(10)
            .and_then(|v| v.checked_add(ch as u32 - '0' as u32))
            .ok_or_else(|| DocError::InvalidInput(format!("无效的单元格地址: {cell}")))?;
        digits += 1;
    }
    if digits == 0 || digits > 7 || row == 0 || row > 1_048_576 {
        return Err(DocError::InvalidInput(format!("无效的单元格地址: {cell}")));
    }
    Ok(CellPos { row, col })
}

pub fn a1_of(pos: CellPos) -> String {
    let mut name = String::new();
    let mut col = pos.col;
    while col > 0 {
        let rem = (col - 1) % 26;
        name.insert(0, (b'A' + rem as u8) as char);
        col = (col - 1) / 26;
    }
    format!("{name}{}", pos.row)
}

/// Normalised range string `A1:C5` (display coordinates) for a rectangle.
pub fn range_of(r1: u32, c1: u32, r2: u32, c2: u32) -> String {
    format!(
        "{}:{}",
        a1_of(CellPos { row: r1, col: c1 }),
        a1_of(CellPos { row: r2, col: c2 })
    )
}

/// Resolve a `SheetRef` to the human sheet name and worksheet part using
/// `xl/workbook.xml` and its relationships.
pub fn resolve_sheet(bytes: &[u8], sheet: &SheetRef) -> Result<(String, String), DocError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| DocError::InvalidInput("无法打开工作簿".into()))?;
    let workbook = read_entry(&mut archive, "xl/workbook.xml")?
        .ok_or_else(|| DocError::InvalidInput("工作簿缺少 xl/workbook.xml".into()))?;
    let rels = read_entry(&mut archive, "xl/_rels/workbook.xml.rels")?.unwrap_or_default();
    let workbook_doc = roxmltree::Document::parse(&workbook)
        .map_err(|e| DocError::InvalidInput(format!("workbook.xml 无法解析: {e}")))?;
    let rels_doc = roxmltree::Document::parse(&rels).ok();
    let mut targets: BTreeMap<String, String> = BTreeMap::new();
    if let Some(rels_doc) = rels_doc {
        for rel in rels_doc
            .descendants()
            .filter(|n| n.tag_name().name() == "Relationship")
        {
            let id = rel.attribute("Id");
            let target = rel.attribute("Target");
            if let (Some(id), Some(target)) = (id, target) {
                targets.insert(id.to_owned(), normalize_target(target));
            }
        }
    }
    let sheets: Vec<(String, String)> = workbook_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "sheet")
        .filter_map(|node| {
            let name = node.attribute("name")?.to_owned();
            let rid = node
                .attributes()
                .find(|a| a.name() == "id")
                .map(|a| a.value().to_owned())?;
            let target = targets.get(&rid)?.clone();
            Some((name, target))
        })
        .collect();
    match sheet {
        SheetRef::Name(name) => {
            let trimmed = name.trim();
            let (found, part) = sheets
                .iter()
                .find(|(sheet_name, _)| sheet_name == trimmed)
                .ok_or_else(|| DocError::InputRejected(format!("找不到工作表: {trimmed}")))?;
            Ok((found.clone(), part.clone()))
        }
        SheetRef::Index(index) => {
            if *index == 0 {
                return Err(DocError::InvalidInput("无效的工作表编号".into()));
            }
            let (found, part) = sheets
                .get((*index - 1) as usize)
                .ok_or_else(|| DocError::InputRejected(format!("找不到工作表编号 {index}")))?;
            Ok((found.clone(), part.clone()))
        }
    }
}

fn normalize_target(target: &str) -> String {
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

fn read_entry(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
) -> Result<Option<String>, DocError> {
    match archive.by_name(name) {
        Ok(mut entry) => {
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|e| DocError::InvalidInput(format!("无法读取 {name}: {e}")))?;
            Ok(Some(text))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(error) => Err(DocError::InvalidInput(format!("无法读取 {name}: {error}"))),
    }
}

/// The sheet a `set_cell`/`set_formula`/`apply_cells` op targets (the op-level
/// sheet; per-edit overrides must match it in the engine batch).
pub fn op_sheet<'a>(kind: &'a DocOpKind) -> Option<&'a SheetRef> {
    match kind {
        DocOpKind::SetCell { sheet, .. }
        | DocOpKind::SetFormula { sheet, .. }
        | DocOpKind::ApplyCells { sheet, .. } => Some(sheet),
        _ => None,
    }
}

/// Cells touched by an op (for scope checks and unaffected-cell assertions).
pub fn edited_cells(kind: &DocOpKind) -> Vec<(SheetRef, CellPos)> {
    match kind {
        DocOpKind::SetCell { sheet, cell, .. } | DocOpKind::SetFormula { sheet, cell, .. } => {
            parse_a1(cell)
                .map(|pos| vec![(sheet.clone(), pos)])
                .unwrap_or_default()
        }
        DocOpKind::ApplyCells { sheet, edits } => edits
            .iter()
            .filter_map(|edit| {
                let pos = parse_a1(&edit.cell).ok()?;
                Some((edit.sheet.clone().unwrap_or_else(|| sheet.clone()), pos))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Validate the shape of `apply_cells` ops before any engine call. Returns the
/// total edit count. Shared by the transaction layer and tests.
pub fn validate_apply_cells(edits: &[CellEdit]) -> Result<(), DocError> {
    if edits.is_empty() {
        return Err(DocError::InvalidInput(
            "apply_cells 需要至少一项编辑".into(),
        ));
    }
    if edits.len() > 2000 {
        return Err(DocError::InvalidInput("一次最多编辑 2000 个单元格".into()));
    }
    let mut written: BTreeSet<String> = BTreeSet::new();
    for edit in edits {
        let pos = parse_a1(&edit.cell)?;
        let address = a1_of(pos);
        let writes = edit.writes_value();
        let styled = edit.has_style();
        if !writes && !styled {
            return Err(DocError::InvalidInput(format!(
                "单元格 {address} 的编辑既没有值也没有样式"
            )));
        }
        if let Some(style) = &edit.style {
            validate_style(style, &address)?;
        }
        if writes {
            if edit.value.is_some() && edit.formula.is_some() {
                return Err(DocError::InvalidInput(format!(
                    "单元格 {address} 不能同时写值和公式"
                )));
            }
            if edit.formula.is_some() && (edit.blank || edit.value.is_some()) {
                return Err(DocError::InvalidInput(format!(
                    "单元格 {address} 不能同时写公式和空值"
                )));
            }
            if !written.insert(address.clone()) {
                return Err(DocError::InputRejected(format!(
                    "同一批中重复写入单元格 {address}"
                )));
            }
        }
        if let Some(formula) = &edit.formula {
            validate_formula(formula, &address)?;
        }
        if let Some(CellValue::String(text)) = &edit.value {
            if text.chars().count() > 32_767 {
                return Err(DocError::InvalidInput(format!(
                    "单元格 {address} 文本超过 32767 字符"
                )));
            }
            if text
                .chars()
                .any(|c| matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'))
            {
                return Err(DocError::InvalidInput(format!(
                    "单元格 {address} 文本包含控制字符"
                )));
            }
        }
        if let Some(CellValue::Number(number)) = &edit.value {
            if number.as_f64().is_some_and(|v| !v.is_finite()) {
                return Err(DocError::InvalidInput(format!("单元格 {address} 数字无效")));
            }
        }
    }
    Ok(())
}

fn validate_formula(formula: &str, address: &str) -> Result<(), DocError> {
    let trimmed = formula.trim();
    let body = trimmed.strip_prefix('=').unwrap_or(trimmed).trim();
    if body.is_empty() {
        return Err(DocError::InvalidInput(format!("单元格 {address} 公式为空")));
    }
    if body.starts_with('=') {
        return Err(DocError::InvalidInput(format!(
            "单元格 {address} 公式开头只能有一个 ="
        )));
    }
    if body.len() > 8192 {
        return Err(DocError::InvalidInput(format!(
            "单元格 {address} 公式超过 8 KB"
        )));
    }
    if body.chars().any(|c| matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\r' | '\n' | '\t')) {
        return Err(DocError::InvalidInput(format!(
            "单元格 {address} 公式包含控制字符"
        )));
    }
    Ok(())
}

fn valid_hex(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn validate_style(style: &CellStyle, address: &str) -> Result<(), DocError> {
    for (label, color) in [
        ("填充色", &style.fill_color),
        ("字体颜色", &style.font_color),
    ] {
        if let Some(color) = color {
            if !valid_hex(color) {
                return Err(DocError::InvalidInput(format!(
                    "单元格 {address} 的{label}必须是 #RRGGBB: {color}"
                )));
            }
        }
    }
    if let Some(size) = style.font_size {
        if !(size > 0.0 && size <= 409.0) {
            return Err(DocError::InvalidInput(format!(
                "单元格 {address} 的字号无效: {size}"
            )));
        }
    }
    if let Some(family) = &style.font_family {
        if family.trim().is_empty() || family.chars().count() > 128 {
            return Err(DocError::InvalidInput(format!(
                "单元格 {address} 的字体名称无效"
            )));
        }
    }
    if let Some(format) = &style.number_format {
        if format.is_empty() || format.chars().count() > 255 {
            return Err(DocError::InvalidInput(format!(
                "单元格 {address} 的数字格式无效"
            )));
        }
    }
    if let Some(align) = &style.horizontal_alignment {
        if !matches!(
            align.as_str(),
            "general"
                | "left"
                | "center"
                | "right"
                | "justify"
                | "centerContinuous"
                | "distributed"
        ) {
            return Err(DocError::InvalidInput(format!(
                "单元格 {address} 的水平对齐无效: {align}"
            )));
        }
    }
    for (label, border) in [
        ("上边框", &style.border_top),
        ("下边框", &style.border_bottom),
        ("左边框", &style.border_left),
        ("右边框", &style.border_right),
    ] {
        if let Some(border) = border {
            const STYLES: &[&str] = &[
                "thin",
                "medium",
                "thick",
                "dashed",
                "dotted",
                "double",
                "hair",
                "dashDot",
                "dashDotDot",
                "mediumDashed",
                "mediumDashDot",
                "mediumDashDotDot",
                "slantDashDot",
            ];
            if !STYLES.contains(&border.style.as_str()) {
                return Err(DocError::InvalidInput(format!(
                    "单元格 {address} 的{label}样式无效: {}",
                    border.style
                )));
            }
            if let Some(color) = &border.color {
                if !valid_hex(color) {
                    return Err(DocError::InvalidInput(format!(
                        "单元格 {address} 的{label}颜色无效: {color}"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Independent allowed-change list for an XLSX candidate, derived only from
/// the requested ops, the base package layout and the resolved worksheet
/// parts:
///  - always: `xl/sharedStrings.xml` (value edits may rewrite shared strings)
///  - `xl/workbook.xml` only when a formula is written (calcPr fullCalcOnLoad)
///  - `xl/styles.xml` only when a style is edited (created if absent)
///  - the targeted worksheet part(s)
///  - when a formula is written on a workbook that has `xl/calcChain.xml`,
///    the gateway drops that stale part and its package wiring
///    (`[Content_Types].xml`, `xl/_rels/workbook.xml.rels`) — allowed only as
///    a companion of that declared removal.
pub fn allowed_entries(
    base_entries: &BTreeMap<String, String>,
    sheet_parts: &[String],
    ops: &[DocOp],
) -> (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>) {
    let mut allowed: BTreeSet<String> = BTreeSet::new();
    let mut removed: BTreeSet<String> = BTreeSet::new();
    let mut added: BTreeSet<String> = BTreeSet::new();
    allowed.insert("xl/sharedStrings.xml".into());
    for part in sheet_parts {
        allowed.insert(part.clone());
    }
    let mut writes_formula = false;
    let mut writes_style = false;
    for op in ops {
        match &op.kind {
            DocOpKind::SetFormula { .. } => writes_formula = true,
            DocOpKind::ApplyCells { edits, .. } => {
                for edit in edits {
                    if edit.has_style() {
                        writes_style = true;
                    }
                    if edit.formula.is_some() {
                        writes_formula = true;
                    }
                }
            }
            _ => {}
        }
    }
    if writes_style {
        if base_entries.contains_key("xl/styles.xml") {
            allowed.insert("xl/styles.xml".into());
        } else {
            added.insert("xl/styles.xml".into());
            allowed.insert("[Content_Types].xml".into());
            allowed.insert("xl/_rels/workbook.xml.rels".into());
        }
    }
    if writes_formula {
        allowed.insert("xl/workbook.xml".into());
        if base_entries.contains_key("xl/calcChain.xml") {
            removed.insert("xl/calcChain.xml".into());
            allowed.insert("[Content_Types].xml".into());
            allowed.insert("xl/_rels/workbook.xml.rels".into());
        }
    }
    (allowed, removed, added)
}

/// Compare base and candidate packages: which entries changed (modified /
/// added / removed). Returns `(changed, unexpected)` where `changed` lists
/// every changed entry as (path, status).
pub fn diff_entries(
    base: &BTreeMap<String, String>,
    candidate: &BTreeMap<String, String>,
    allowed: &BTreeSet<String>,
    removed: &BTreeSet<String>,
    added: &BTreeSet<String>,
) -> (Vec<(String, &'static str)>, Vec<String>) {
    let mut changed = Vec::new();
    let mut unexpected = Vec::new();
    let names: BTreeSet<&String> = base.keys().chain(candidate.keys()).collect();
    for name in names {
        let status = match (base.get(name), candidate.get(name)) {
            (Some(x), Some(y)) if x == y => continue,
            (Some(_), Some(_)) => "modified",
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (None, None) => continue,
        };
        let permitted = match status {
            "removed" => removed.contains(name) || allowed.contains(name),
            "added" => added.contains(name),
            _ => allowed.contains(name),
        };
        if !permitted {
            unexpected.push(name.clone());
        }
        changed.push((name.clone(), status));
    }
    (changed, unexpected)
}

/// A cell's content as `office::process` reports it: `(text, formula)` where a
/// formula cell has `text == "=<formula>"` in the legacy block model.
type CellContent = (Option<String>, Option<String>);

fn cell_map(bytes: &[u8], path: &str) -> Result<BTreeMap<(String, String), CellContent>, DocError> {
    let blocks = super::office::process(bytes, path, &[])
        .map_err(|e| DocError::InputRejected(format!("无法解析工作簿: {e}")))?
        .1;
    let mut map = BTreeMap::new();
    for block in blocks {
        let (Some(sheet), Some(cell)) = (
            block
                .sheet
                .clone()
                .or_else(|| block.sheet_index.map(|i| format!("#{i}"))),
            block.cell.clone(),
        ) else {
            continue;
        };
        let key = (cell.to_ascii_uppercase(), sheet);
        map.insert(key, (Some(block.text), block.formula));
    }
    Ok(map)
}

/// Independent Rust verification of an XLSX Node-engine candidate.
pub fn validate_xlsx_candidate(
    base: &[u8],
    candidate: &[u8],
    ops: &[DocOp],
) -> Result<
    (
        Vec<(String, &'static str)>,
        Vec<(String, String, String, String)>,
        Vec<(String, String)>,
    ),
    DocError,
> {
    if base == candidate {
        return Err(DocError::InputRejected("候选内容未发生变化".into()));
    }
    let base_entries = entry_digests(base)?;
    let cand_entries = entry_digests(candidate)?;
    let sheet_parts = targeted_parts(base, ops)?;
    let (allowed, removed, added) = allowed_entries(&base_entries, &sheet_parts, ops);
    let (changed, unexpected) =
        diff_entries(&base_entries, &cand_entries, &allowed, &removed, &added);
    if !unexpected.is_empty() {
        return Err(DocError::InputRejected(format!(
            "候选修改了允许范围之外的部件: {}",
            unexpected.join(", ")
        )));
    }
    if changed.is_empty() {
        return Err(DocError::InputRejected("候选内容未发生变化".into()));
    }
    // Re-open both packages as OOXML and verify cell-level invariants.
    let before = cell_map(base, "book.xlsx")?;
    let after = cell_map(candidate, "book.xlsx")?;
    let mut targets: BTreeSet<(String, String, String)> = BTreeSet::new();
    for op in ops {
        match &op.kind {
            DocOpKind::SetCell { sheet, cell, .. } | DocOpKind::SetFormula { sheet, cell, .. } => {
                let name = sheet_label(base, sheet)?;
                targets.insert((name, a1_of(parse_a1(cell)?), "edit".into()));
            }
            DocOpKind::ApplyCells { sheet, edits } => {
                for edit in edits {
                    let target_sheet = edit.sheet.as_ref().unwrap_or(sheet);
                    let name = sheet_label(base, target_sheet)?;
                    targets.insert((name, a1_of(parse_a1(&edit.cell)?), "edit".into()));
                }
            }
            _ => {}
        }
    }
    // Every unselected cell keeps its text and formula; no unselected cell is
    // added or removed.
    for (key, value) in &before {
        let target = targets
            .iter()
            .any(|(sheet, cell, _)| sheet == &key.1 && cell == &key.0);
        if target {
            continue;
        }
        match after.get(key) {
            Some(next) if next == value => {}
            _ => {
                return Err(DocError::InputRejected(format!(
                    "候选修改了未选中的单元格: {}!{}",
                    key.1, key.0
                )));
            }
        }
    }
    for key in after.keys() {
        if before.contains_key(key) {
            continue;
        }
        let target = targets
            .iter()
            .any(|(sheet, cell, _)| sheet == &key.1 && cell == &key.0);
        if !target {
            return Err(DocError::InputRejected(format!(
                "候选写入了未选中的单元格: {}!{}",
                key.1, key.0
            )));
        }
    }
    // Recompute the expected content of targeted cells from the ops and check.
    let mut expected: BTreeMap<(String, String), CellContent> = BTreeMap::new();
    for op in ops {
        match &op.kind {
            DocOpKind::SetCell { sheet, cell, value } => {
                let name = sheet_label(base, sheet)?;
                expected.insert((a1_of(parse_a1(cell)?), name), cell_value_text(value));
            }
            DocOpKind::SetFormula {
                sheet,
                cell,
                formula,
            } => {
                let name = sheet_label(base, sheet)?;
                let body = formula.trim().trim_start_matches('=').trim().to_owned();
                expected.insert(
                    (a1_of(parse_a1(cell)?), name),
                    (Some(format!("={body}")), Some(body)),
                );
            }
            DocOpKind::ApplyCells { sheet, edits } => {
                for edit in edits {
                    let target_sheet = edit.sheet.as_ref().unwrap_or(sheet);
                    let name = sheet_label(base, target_sheet)?;
                    let address = a1_of(parse_a1(&edit.cell)?);
                    let existing = before
                        .get(&(address.clone(), name.clone()))
                        .cloned()
                        .unwrap_or((None, None));
                    if edit.writes_value() {
                        if let Some(formula) = &edit.formula {
                            let body = formula.trim().trim_start_matches('=').trim().to_owned();
                            expected
                                .insert((address, name), (Some(format!("={body}")), Some(body)));
                        } else if edit.blank {
                            expected.insert((address, name), (Some(String::new()), None));
                        } else {
                            let value = edit
                                .value
                                .clone()
                                .unwrap_or(CellValue::String(String::new()));
                            expected.insert((address, name), cell_value_text(&value));
                        }
                    } else {
                        // Style-only edit: content (including absence) is kept.
                        expected.insert((address, name), existing);
                    }
                }
            }
            _ => {}
        }
    }
    let mut affected = Vec::new();
    for ((cell, sheet), want) in &expected {
        let got = after
            .get(&(cell.clone(), sheet.clone()))
            .cloned()
            .unwrap_or((None, None));
        let before_text = before
            .get(&(cell.clone(), sheet.clone()))
            .and_then(|v| v.0.clone())
            .unwrap_or_default();
        let got_text = got.0.clone().unwrap_or_default();
        // Compare: formula cells compare by formula; value cells by text.
        let matches = match (&want.1, &got.1) {
            (Some(want_formula), Some(got_formula)) => want_formula == got_formula,
            (None, None) => want.0.as_deref().unwrap_or("") == got_text,
            _ => false,
        };
        if !matches {
            return Err(DocError::InputRejected(format!(
                "候选未按请求写入单元格 {sheet}!{cell}（期望 {:?}，实际 {:?}）",
                want, got
            )));
        }
        affected.push((sheet.clone(), cell.clone(), before_text, got_text));
    }
    Ok((changed, affected, Vec::new()))
}

/// Resolve a SheetRef to a display sheet label for comparison (name when
/// resolvable, otherwise the index label used by `cell_map`).
fn sheet_label(bytes: &[u8], sheet: &SheetRef) -> Result<String, DocError> {
    match resolve_sheet(bytes, sheet) {
        Ok((name, _)) => Ok(name),
        Err(_) => match sheet {
            SheetRef::Name(name) => Ok(name.clone()),
            SheetRef::Index(index) => Ok(format!("#{index}")),
        },
    }
}

fn cell_value_text(value: &CellValue) -> CellContent {
    match value {
        CellValue::String(text) => (Some(text.clone()), None),
        CellValue::Number(number) => (Some(number.to_string()), None),
        CellValue::Bool(flag) => (
            Some(if *flag { "true".into() } else { "false".into() }),
            None,
        ),
    }
}

/// Worksheet parts referenced by the batch, resolved from the base package.
fn targeted_parts(base: &[u8], ops: &[DocOp]) -> Result<Vec<String>, DocError> {
    let mut parts = BTreeSet::new();
    for op in ops {
        match &op.kind {
            DocOpKind::SetCell { sheet, .. } | DocOpKind::SetFormula { sheet, .. } => {
                parts.insert(resolve_sheet(base, sheet)?.1);
            }
            DocOpKind::ApplyCells { sheet, edits } => {
                for edit in edits {
                    let target = edit.sheet.as_ref().unwrap_or(sheet);
                    parts.insert(resolve_sheet(base, target)?.1);
                }
            }
            _ => {}
        }
    }
    Ok(parts.into_iter().collect())
}

/// The op kinds an XLSX Node candidate may carry.
pub fn is_xlsx_op(kind: &DocOpKind) -> bool {
    matches!(
        kind,
        DocOpKind::SetCell { .. } | DocOpKind::SetFormula { .. } | DocOpKind::ApplyCells { .. }
    )
}
