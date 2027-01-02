use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};

const MAX_XML_BUDGET: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCellRef {
    pub table: usize,
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Block {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sheet_protected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size_half_points: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment: Option<String>,
    pub id: usize,
    pub label: String,
    pub text: String,
    pub editable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub table: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slide: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape_id: Option<u32>,
    /// [x, y, cx, cy] in EMU. Local, top-level transforms only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds_emu: Option<[i64; 4]>,
    /// PPTX: stable object identity carried in a16:creationId (preferred over shape_id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_id: Option<String>,
    /// PPTX: cNvPr ids of enclosing group shapes, outermost first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_path: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_ref: Option<TableCellRef>,
    /// DOCX: true when every text run in the paragraph is bold/italic/underlined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<bool>,
    /// DOCX: uniform RGB color (without #) across the paragraph's text runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub id: usize,
    pub text: String,
}

pub(super) fn local_name<'a, 'input>(node: &roxmltree::Node<'a, 'input>) -> &'input str {
    node.tag_name().name()
}

pub(super) fn docx_paragraph(node: &roxmltree::Node<'_, '_>) -> bool {
    local_name(node) == "p"
        && !node
            .ancestors()
            .skip(1)
            .any(|ancestor| local_name(&ancestor) == "p")
        && (node.descendants().any(|child| local_name(&child) == "t")
            || node
                .children()
                .filter(|c| c.is_element())
                .all(|c| local_name(&c) == "pPr"))
}

/// Stable document-order ids for docx paragraphs: existing w14:paraId wins;
/// otherwise a content fingerprint (with a suffix for identical paragraphs).
pub(crate) fn docx_block_ids(doc: &roxmltree::Document<'_>) -> Vec<(usize, String)> {
    let mut occurrences: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for node in doc.descendants().filter(docx_paragraph) {
        let para_id = node
            .attributes()
            .find(|attr| attr.name() == "paraId")
            .map(|attr| attr.value())
            .filter(|value| !value.is_empty());
        let id = if let Some(para_id) = para_id {
            format!("p-{}", para_id.to_ascii_lowercase())
        } else {
            let text = strings(node);
            let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
            let short = digest[..12].to_owned();
            let count = occurrences.entry(short.clone()).or_insert(0);
            *count += 1;
            if *count == 1 {
                format!("p-{short}")
            } else {
                format!("p-{short}-{}", *count)
            }
        };
        out.push((node.range().start, id));
    }
    out
}

fn sheet_num_from_part(path: &str) -> Option<u32> {
    path.strip_prefix("xl/worksheets/sheet")?
        .strip_suffix(".xml")?
        .parse::<u32>()
        .ok()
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

fn sheet_names(src: &mut ArchiveReader<'_>, budget: &mut usize) -> HashMap<u32, String> {
    let names: Vec<String> = src.file_names().map(str::to_owned).collect();
    let mut map = HashMap::new();
    if !names.iter().any(|name| name == "xl/workbook.xml")
        || !names
            .iter()
            .any(|name| name == "xl/_rels/workbook.xml.rels")
    {
        return map;
    }
    let (Ok(workbook), Ok(rels)) = (
        xml_part(src, "xl/workbook.xml", budget),
        xml_part(src, "xl/_rels/workbook.xml.rels", budget),
    ) else {
        return map;
    };
    let (Ok(workbook), Ok(rels)) = (
        roxmltree::Document::parse(&workbook),
        roxmltree::Document::parse(&rels),
    ) else {
        return map;
    };
    let mut targets = HashMap::new();
    for rel in rels
        .descendants()
        .filter(|node| local_name(node) == "Relationship")
    {
        if let (Some(id), Some(target)) = (rel.attribute("Id"), rel.attribute("Target")) {
            targets.insert(id.to_owned(), normalize_rel_target(target));
        }
    }
    for sheet in workbook
        .descendants()
        .filter(|node| local_name(node) == "sheet")
    {
        let name = sheet.attribute("name");
        let rid = sheet
            .attributes()
            .find(|attr| attr.name() == "id")
            .map(|attr| attr.value());
        let (Some(name), Some(rid)) = (name, rid) else {
            continue;
        };
        let Some(target) = targets.get(rid) else {
            continue;
        };
        if let Some(num) = sheet_num_from_part(target) {
            map.insert(num, name.to_owned());
        }
    }
    map
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

type ArchiveReader<'a> = zip::ZipArchive<std::io::Cursor<&'a [u8]>>;
fn xml_part(src: &mut ArchiveReader<'_>, name: &str, budget: &mut usize) -> Result<String> {
    let mut xml = String::new();
    src.by_name(name)?
        .take(*budget as u64 + 1)
        .read_to_string(&mut xml)?;
    anyhow::ensure!(xml.len() <= *budget, "文件内容过大，无法在侧栏编辑");
    *budget -= xml.len();
    Ok(xml)
}

fn strings(node: roxmltree::Node<'_, '_>) -> String {
    node.descendants()
        .filter(|n| local_name(n) == "t")
        .filter_map(|n| n.text())
        .collect()
}

fn docx_style(node: roxmltree::Node<'_, '_>) -> Option<String> {
    let ppr = node.children().find(|child| local_name(child) == "pPr")?;
    let pstyle = ppr.children().find(|child| local_name(child) == "pStyle")?;
    pstyle
        .attributes()
        .find(|attr| attr.name() == "val")
        .map(|attr| attr.value().to_owned())
}

fn docx_run_on(run: roxmltree::Node<'_, '_>, name: &str) -> Option<bool> {
    let rpr = run.children().find(|child| local_name(child) == "rPr")?;
    let flag = rpr.children().find(|child| local_name(child) == name)?;
    let val = flag
        .attributes()
        .find(|attr| attr.name() == "val")
        .map(|attr| attr.value());
    Some(!matches!(val, Some("0" | "false" | "off" | "none")))
}

fn docx_run_color(run: roxmltree::Node<'_, '_>) -> Option<String> {
    let rpr = run.children().find(|child| local_name(child) == "rPr")?;
    let color = rpr.children().find(|child| local_name(child) == "color")?;
    let val = color
        .attributes()
        .find(|attr| attr.name() == "val")
        .map(|attr| attr.value())?;
    if val.eq_ignore_ascii_case("auto") || val.is_empty() {
        None
    } else {
        Some(val.to_ascii_uppercase())
    }
}

/// Uniform run formatting exposed to the editor (None field = not formatted on every run).
fn docx_run_format(
    node: roxmltree::Node<'_, '_>,
) -> (Option<bool>, Option<bool>, Option<bool>, Option<String>) {
    let runs: Vec<_> = node
        .descendants()
        .filter(|candidate| {
            local_name(candidate) == "r"
                && candidate
                    .descendants()
                    .any(|child| local_name(&child) == "t")
                && candidate
                    .ancestors()
                    .skip(1)
                    .find(|ancestor| local_name(ancestor) == "p")
                    .is_some_and(|paragraph| paragraph.range() == node.range())
        })
        .collect();
    if runs.is_empty() {
        return (None, None, None, None);
    }
    let all = |name: &str| {
        runs.iter()
            .all(|run| docx_run_on(*run, name) == Some(true))
            .then_some(true)
    };
    let color = {
        let first = docx_run_color(runs[0]);
        match first {
            Some(value)
                if runs
                    .iter()
                    .all(|run| docx_run_color(*run).as_deref() == Some(value.as_str())) =>
            {
                Some(value)
            }
            _ => None,
        }
    };
    (all("b"), all("i"), all("u"), color)
}

fn docx_table_ref(
    doc: &roxmltree::Document<'_>,
    node: roxmltree::Node<'_, '_>,
) -> Option<TableCellRef> {
    let cell = node
        .ancestors()
        .find(|ancestor| local_name(ancestor) == "tc")?;
    let row = cell
        .ancestors()
        .skip(1)
        .find(|ancestor| local_name(ancestor) == "tr")?;
    let table = row
        .ancestors()
        .skip(1)
        .find(|ancestor| local_name(ancestor) == "tbl")?;
    let table_index = doc
        .descendants()
        .filter(|candidate| local_name(candidate) == "tbl")
        .take_while(|candidate| candidate.range().start < table.range().start)
        .count();
    let parent = row.parent()?;
    let row_index = parent
        .children()
        .filter(|child| local_name(child) == "tr")
        .take_while(|child| child.range().start < row.range().start)
        .count();
    let row_parent = cell.parent()?;
    let col_index = row_parent
        .children()
        .filter(|child| local_name(child) == "tc")
        .take_while(|child| child.range().start < cell.range().start)
        .count();
    Some(TableCellRef {
        table: table_index,
        row: row_index,
        col: col_index,
    })
}

fn pptx_bounds(node: roxmltree::Node<'_, '_>) -> Option<[i64; 4]> {
    let shape = node.ancestors().find(|n| local_name(n) == "sp")?;
    if local_name(&shape.parent_element()?) != "spTree" {
        return None;
    }
    let props = shape.children().find(|n| local_name(n) == "spPr")?;
    let xfrm = props.children().find(|n| local_name(n) == "xfrm")?;
    let off = xfrm.children().find(|n| local_name(n) == "off")?;
    let ext = xfrm.children().find(|n| local_name(n) == "ext")?;
    Some([
        off.attribute("x")?.parse().ok()?,
        off.attribute("y")?.parse().ok()?,
        ext.attribute("cx")?.parse().ok()?,
        ext.attribute("cy")?.parse().ok()?,
    ])
}

fn pptx_shape(node: roxmltree::Node<'_, '_>) -> (Option<String>, Option<u32>) {
    let Some(shape) = node.ancestors().find(|ancestor| {
        matches!(
            local_name(ancestor),
            "sp" | "cxnSp" | "graphicFrame" | "pic"
        )
    }) else {
        return (None, None);
    };
    let Some(props) = shape
        .descendants()
        .find(|candidate| local_name(candidate) == "cNvPr")
    else {
        return (None, None);
    };
    let id = props
        .attribute("id")
        .and_then(|value| value.parse::<u32>().ok());
    let name = props.attribute("name").map(str::to_owned);
    (name, id)
}

/// Stable object identity: a16:creationId lives inside cNvPr/extLst.
pub(super) fn pptx_creation_id(node: roxmltree::Node<'_, '_>) -> Option<String> {
    let shape = node.ancestors().find(|ancestor| {
        matches!(
            local_name(ancestor),
            "sp" | "cxnSp" | "graphicFrame" | "pic"
        )
    })?;
    let props = shape
        .descendants()
        .find(|candidate| local_name(candidate) == "cNvPr")?;
    props
        .descendants()
        .find(|candidate| local_name(candidate) == "creationId")
        .and_then(|candidate| candidate.attribute("id"))
        .map(str::to_owned)
}

/// cNvPr ids of enclosing group shapes (outermost first), empty for top-level objects.
pub(super) fn pptx_group_path(node: roxmltree::Node<'_, '_>) -> Vec<u32> {
    let mut path: Vec<u32> = node
        .ancestors()
        .filter(|ancestor| local_name(ancestor) == "grpSp")
        .filter_map(|group| {
            group
                .descendants()
                .find(|candidate| local_name(candidate) == "cNvPr")
                .and_then(|props| props.attribute("id"))
                .and_then(|value| value.parse::<u32>().ok())
        })
        .collect();
    path.reverse();
    path
}

// Discover and patch in the same traversal so block IDs always refer to the displayed XML.
pub fn process(bytes: &[u8], path: &str, edits: &[Edit]) -> Result<(Vec<u8>, Vec<Block>)> {
    crate::documents::zip_guard::validate_zip(bytes)?;
    anyhow::ensure!(edits.len() <= 2000, "一次最多修改 2000 项");
    let mut pending = HashMap::new();
    for edit in edits {
        anyhow::ensure!(
            pending.insert(edit.id, edit.text.as_str()).is_none(),
            "duplicate edit id"
        );
        anyhow::ensure!(
            edit.text.len() <= 1_000_000
                && !edit
                    .text
                    .chars()
                    .any(|c| matches!(c, '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}')),
            "请使用单行文本"
        );
    }
    let mut src = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let mut budget = MAX_XML_BUDGET;
    let mut shared = Vec::new();
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let prefix = match ext.as_str() {
        "docx" => "word/document.xml",
        "pptx" => "ppt/slides/slide",
        "xlsx" => "xl/worksheets/sheet",
        _ => anyhow::bail!("仅支持 DOCX、XLSX 和 PPTX"),
    };
    if ext == "xlsx" && src.file_names().any(|n| n == "xl/sharedStrings.xml") {
        let xml = xml_part(&mut src, "xl/sharedStrings.xml", &mut budget)?;
        let doc = roxmltree::Document::parse(&xml)?;
        shared.extend(
            doc.descendants()
                .filter(|n| local_name(n) == "si")
                .map(strings),
        );
    }
    let sheet_names = if ext == "xlsx" {
        sheet_names(&mut src, &mut budget)
    } else {
        HashMap::new()
    };
    let mut parts: Vec<_> = src
        .file_names()
        .filter_map(|name| {
            let num = if name == prefix && ext == "docx" {
                0
            } else if ext != "docx" {
                name.strip_prefix(prefix)?
                    .strip_suffix(".xml")?
                    .parse::<usize>()
                    .ok()?
            } else {
                return None;
            };
            Some((num, name.to_owned()))
        })
        .collect();
    anyhow::ensure!(!parts.is_empty(), "未找到可编辑的文档内容");
    parts.sort();
    let mut changed = HashMap::new();
    let mut blocks = Vec::new();
    let mut text_size = 0;
    for (num, name) in parts {
        let xml = xml_part(&mut src, &name, &mut budget)?;
        let doc = roxmltree::Document::parse(&xml)?;
        let docx_ids: HashMap<usize, String> = if ext == "docx" {
            docx_block_ids(&doc).into_iter().collect()
        } else {
            HashMap::new()
        };
        let mut ops = Vec::new();
        let sheet = ext == "xlsx";
        let protected = sheet
            && doc
                .descendants()
                .any(|n| local_name(&n) == "sheetProtection");
        // Keep an empty worksheet addressable without fabricating a cell value.
        if sheet && !doc.descendants().any(|n| local_name(&n) == "c") {
            anyhow::ensure!(blocks.len() < 50000, "工作表过多");
            blocks.push(Block {
                id: blocks.len(),
                sheet: sheet_names.get(&(num as u32)).cloned(),
                sheet_index: Some(num as u32),
                sheet_protected: protected,
                ..Block::default()
            });
        }
        for node in doc
            .descendants()
            .filter(|n| local_name(n) == if sheet { "c" } else { "p" })
        {
            let id = blocks.len();
            let table = node.ancestors().any(|n| local_name(&n) == "tc");
            let mut runs = Vec::new();
            let (label, text, editable) = if sheet {
                let cell = node.attribute("r").unwrap_or("?");
                let ty = node.attribute("t").unwrap_or("n");
                let value = node
                    .children()
                    .find(|n| local_name(n) == "v")
                    .and_then(|n| n.text())
                    .unwrap_or("");
                let formula = node.children().find(|n| local_name(n) == "f");
                let text = if let Some(f) = formula {
                    format!("={}", f.text().unwrap_or(""))
                } else {
                    match ty {
                        "s" => shared
                            .get(value.parse::<usize>()?)
                            .context("无效的共享字符串")?
                            .clone(),
                        "b" => {
                            if value == "1" || value.eq_ignore_ascii_case("true") {
                                "true".into()
                            } else {
                                "false".into()
                            }
                        }
                        "inlineStr" => strings(node),
                        _ => value.to_owned(),
                    }
                };
                let safe = !protected
                    && formula.is_none()
                    && matches!(ty, "s" | "inlineStr" | "n" | "str")
                    && node
                        .children()
                        .filter(|n| n.is_element())
                        .all(|n| local_name(&n) == "v" || local_name(&n) == "is");
                (format!("工作表 {num} · {cell}"), text, safe)
            } else {
                if node.ancestors().skip(1).any(|n| local_name(&n) == "p") {
                    continue;
                }
                let safe = node.children().filter(|n| n.is_element()).all(|n| {
                    local_name(&n) == "pPr"
                        || local_name(&n) == "endParaRPr"
                        || (local_name(&n) == "r"
                            && n.children()
                                .filter(|c| c.is_element())
                                .all(|c| local_name(&c) == "rPr" || local_name(&c) == "t"))
                });
                runs.extend(node.descendants().filter(|n| local_name(n) == "t"));
                if runs.is_empty() && (ext != "docx" || !docx_paragraph(&node)) {
                    continue;
                }
                let label = if ext == "pptx" {
                    format!("幻灯片 {num}")
                } else if table {
                    "表格".into()
                } else {
                    format!("段落 {}", id + 1)
                };
                (label, strings(node), safe)
            };
            text_size += text.len();
            anyhow::ensure!(
                id < 50000 && text_size <= 16 * 1024 * 1024,
                "文档内容过多，无法在侧栏编辑"
            );
            if let Some(value) = pending.remove(&id) {
                anyhow::ensure!(editable, "read-only: {label}");
                if sheet {
                    let raw = &xml[node.range()];
                    let mut open = raw[..raw.find('>').context("无效单元格")?]
                        .trim_end_matches('/')
                        .to_string();
                    if let Some(attr) = node.attribute_node("t") {
                        let range = attr.range();
                        open.replace_range(
                            range.start - node.range().start..range.end - node.range().start,
                            "",
                        );
                    }
                    let tag = open[1..].split_whitespace().next().context("无效单元格")?;
                    let pre = tag.strip_suffix('c').context("无效单元格")?;
                    let numeric = node.attribute("t").unwrap_or("n") == "n"
                        && value.parse::<f64>().is_ok_and(f64::is_finite);
                    let new = if value.is_empty() {
                        format!("{open}/>")
                    } else if numeric {
                        format!("{open}><{pre}v>{value}</{pre}v></{tag}>")
                    } else {
                        format!(
                            "{open} t=\"inlineStr\"><{pre}is><{pre}t xml:space=\"preserve\">{}</{pre}t></{pre}is></{tag}>",
                            escape(value)
                        )
                    };
                    ops.push((node.range(), new));
                } else {
                    if runs.is_empty() {
                        let raw = &xml[node.range()];
                        let tag = raw[1..]
                            .split([' ', '/', '>', '\t', '\n', '\r'])
                            .next()
                            .unwrap();
                        let prefix = tag.strip_suffix('p').context("无效段落")?;
                        let run = format!(
                            "<{prefix}r><{prefix}t xml:space=\"preserve\">{}</{prefix}t></{prefix}r>",
                            escape(value)
                        );
                        if raw.ends_with("/>") {
                            ops.push((
                                node.range().end - 2..node.range().end,
                                format!(">{run}</{tag}>"),
                            ));
                        } else {
                            let pos = node.range().start + raw.rfind("</").context("无效段落")?;
                            ops.push((pos..pos, run));
                        }
                    }
                    let mut rest = value;
                    for (i, t) in runs.iter().enumerate() {
                        let split = if i + 1 == runs.len() {
                            rest.len()
                        } else {
                            rest.char_indices()
                                .nth(t.text().unwrap_or("").chars().count())
                                .map_or(rest.len(), |v| v.0)
                        };
                        let (piece, tail) = rest.split_at(split);
                        rest = tail;
                        let raw = &xml[t.range()];
                        let tag = raw[1..]
                            .split([' ', '/', '>', '\t', '\n', '\r'])
                            .next()
                            .unwrap();
                        ops.push((
                            t.range(),
                            format!("<{tag} xml:space=\"preserve\">{}</{tag}>", escape(piece)),
                        ));
                    }
                }
            }
            let (block_id, style, table_ref) = if ext == "docx" {
                (
                    docx_ids.get(&node.range().start).cloned(),
                    docx_style(node),
                    docx_table_ref(&doc, node),
                )
            } else {
                (None, None, None)
            };
            let (shape, shape_id) = if ext == "pptx" {
                pptx_shape(node)
            } else {
                (None, None)
            };
            let (bold, italic, underline, color) = if ext == "docx" {
                docx_run_format(node)
            } else {
                (None, None, None, None)
            };
            let (sheet_name, sheet_index, cell, formula) = if sheet {
                let cell = node.attribute("r").map(str::to_owned);
                let formula = node
                    .children()
                    .find(|n| local_name(n) == "f")
                    .map(|f| f.text().unwrap_or("").to_owned());
                (
                    sheet_names.get(&(num as u32)).cloned(),
                    Some(num as u32),
                    cell,
                    formula,
                )
            } else {
                (None, None, None, None)
            };
            let property = |name: &str| {
                node.descendants()
                    .find(|n| local_name(n) == name)
                    .and_then(|n| n.attributes().find(|a| a.name() == "val"))
                    .map(|a| a.value())
            };
            blocks.push(Block {
                sheet_protected: protected,
                font_size_half_points: if ext == "docx" {
                    property("sz").and_then(|v| v.parse().ok())
                } else {
                    None
                },
                alignment: if ext == "docx" {
                    property("jc").map(str::to_owned)
                } else {
                    None
                },
                id,
                label,
                text,
                editable,
                table,
                block_id,
                style,
                sheet: sheet_name,
                sheet_index,
                cell,
                formula,
                slide: if ext == "pptx" {
                    Some(num as u32)
                } else {
                    None
                },
                shape,
                shape_id,
                bounds_emu: if ext == "pptx" {
                    pptx_bounds(node)
                } else {
                    None
                },
                creation_id: if ext == "pptx" {
                    pptx_creation_id(node)
                } else {
                    None
                },
                group_path: if ext == "pptx" {
                    let path = pptx_group_path(node);
                    (!path.is_empty()).then_some(path)
                } else {
                    None
                },
                table_ref,
                bold,
                italic,
                underline,
                color,
            });
        }
        if !ops.is_empty() {
            let mut out = String::new();
            let mut cursor = 0;
            for (range, new) in ops {
                anyhow::ensure!(range.start >= cursor, "不支持嵌套编辑");
                out.push_str(&xml[cursor..range.start]);
                out.push_str(&new);
                cursor = range.end;
            }
            out.push_str(&xml[cursor..]);
            roxmltree::Document::parse(&out)?;
            changed.insert(name, out);
        }
    }
    anyhow::ensure!(pending.is_empty(), "无效的编辑位置");
    if edits.is_empty() {
        return Ok((Vec::new(), blocks));
    }
    let mut dst = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..src.len() {
        let f = src.by_index(i)?;
        let name = f.name().to_owned();
        if let Some(xml) = changed.get(&name) {
            let options = f.options();
            drop(f);
            dst.start_file(&name, options)?;
            dst.write_all(xml.as_bytes())?;
        } else {
            dst.raw_copy_file(f)?;
        }
    }
    let out = dst.finish()?.into_inner();
    crate::documents::zip_guard::validate_zip(&out)?;
    Ok((out, blocks))
}
#[cfg(test)]
mod docx_edit_tests {
    use super::*;
    fn docx_text(bytes: &[u8]) -> Result<(Vec<u8>, Vec<Block>)> {
        process(bytes, "test.docx", &[])
    }
    fn edit_docx(bytes: &[u8], edits: &[Edit]) -> Result<Vec<u8>> {
        Ok(process(bytes, "test.docx", edits)?.0)
    }
    fn package(xml: &str) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        z.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        z.write_all(xml.as_bytes()).unwrap();
        z.start_file("word/styles.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"preserve-me").unwrap();
        z.finish().unwrap().into_inner()
    }
    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Title</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>cell old</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:hyperlink><w:r><w:t>linked</w:t></w:r></w:hyperlink></w:p><w:sectPr/></w:body></w:document>"#;
    #[test]
    fn gets_and_edits_cjk_title_and_table_while_preserving_package_parts() {
        let original = package(XML);
        let (_, blocks) = docx_text(&original).unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].text, "Title");
        assert_eq!(blocks[1].text, "cell old");
        assert!(blocks[1].table);
        assert!(!blocks[2].editable);
        let changed = edit_docx(
            &original,
            &[
                Edit {
                    id: 0,
                    text: "中文标题".into(),
                },
                Edit {
                    id: 1,
                    text: "表格内容".into(),
                },
            ],
        )
        .unwrap();
        let (_, after) = docx_text(&changed).unwrap();
        assert_eq!(after[0].text, "中文标题");
        assert_eq!(after[1].text, "表格内容");
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(changed)).unwrap();
        let mut styles = String::new();
        z.by_name("word/styles.xml")
            .unwrap()
            .read_to_string(&mut styles)
            .unwrap();
        assert_eq!(styles, "preserve-me");
        let mut xml = String::new();
        z.by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        assert!(xml.contains("<w:b"));
        assert!(xml.contains("w:val=\"Title\""));
        assert!(xml.contains("linked"));
        assert!(xml.contains("sectPr"));
    }
    #[test]
    fn unsupported_paragraphs_are_read_only_and_duplicate_ids_rejected() {
        let bytes = package(XML);
        let (_, blocks) = docx_text(&bytes).unwrap();
        assert!(!blocks[2].editable);
        assert!(
            edit_docx(
                &bytes,
                &[Edit {
                    id: 2,
                    text: "oops".into()
                }]
            )
            .unwrap_err()
            .to_string()
            .contains("read-only")
        );
        assert!(
            edit_docx(
                &bytes,
                &[
                    Edit {
                        id: 0,
                        text: "a".into()
                    },
                    Edit {
                        id: 0,
                        text: "b".into()
                    }
                ]
            )
            .unwrap_err()
            .to_string()
            .contains("duplicate")
        );
    }
}
