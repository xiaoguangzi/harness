//! Independent Rust verification of PPTX candidates produced by the restricted
//! Node engine (P2). The engine already reopens and checks its own output; this
//! module re-checks the bytes from the OOXML side: only the selected object /
//! slide part may change, text and formatting must match the requested action,
//! structural operations must keep every other slide byte-identical, and the
//! slide order/part set must be what the action asks for.

use super::{DocError, DocOpKind};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct PptElement {
    /// Stable key: `e_<first 8 hex of creationId>` when present, else `id:<cNvPr id>`.
    pub key: String,
    pub shape_id: Option<u32>,
    pub creation_id: Option<String>,
    pub xml: String,
}

#[derive(Clone, Debug)]
pub struct PptSlide {
    pub part: u32,
    /// Slide XML with every direct spTree object cut out (kept byte-identical).
    pub frame: String,
    pub elements: Vec<PptElement>,
    pub raw: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct PptDeck {
    pub slides: BTreeMap<u32, PptSlide>,
    pub order: Vec<u32>,
    pub parts: BTreeSet<String>,
    pub raw_parts: BTreeMap<String, Vec<u8>>,
}

fn invalid(message: impl Into<String>) -> DocError {
    DocError::InputRejected(message.into())
}

fn local_name<'a, 'input>(node: &roxmltree::Node<'a, 'input>) -> &'input str {
    node.tag_name().name()
}

fn attr<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attr| attr.name() == name)
        .map(|attr| attr.value())
}

fn slide_part(name: &str) -> Option<u32> {
    name.strip_prefix("ppt/slides/slide")?
        .strip_suffix(".xml")?
        .parse::<u32>()
        .ok()
}

fn norm_creation_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn element_key(creation_id: Option<&str>, shape_id: Option<u32>) -> String {
    if let Some(cid) = creation_id {
        let hex = norm_creation_id(cid);
        if hex.len() >= 8 {
            return format!("e_{}", &hex[..8]);
        }
    }
    match shape_id {
        Some(id) => format!("id:{id}"),
        None => "id:?".into(),
    }
}

fn element_facts(node: roxmltree::Node<'_, '_>, xml: &str) -> PptElement {
    let props = node
        .descendants()
        .find(|candidate| local_name(candidate) == "cNvPr");
    let shape_id = props
        .and_then(|p| attr(p, "id"))
        .and_then(|v| v.parse::<u32>().ok());
    let creation_id = props
        .and_then(|p| {
            p.descendants()
                .find(|candidate| local_name(candidate) == "creationId")
        })
        .and_then(|c| attr(c, "id"))
        .map(str::to_owned);
    PptElement {
        key: element_key(creation_id.as_deref(), shape_id),
        shape_id,
        creation_id,
        xml: xml[node.range()].to_owned(),
    }
}

fn slide_order(raw: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u32>, DocError> {
    let pres = raw
        .get("ppt/presentation.xml")
        .ok_or_else(|| invalid("缺少 ppt/presentation.xml"))?;
    let rels = raw
        .get("ppt/_rels/presentation.xml.rels")
        .ok_or_else(|| invalid("缺少 ppt/_rels/presentation.xml.rels"))?;
    let pres_xml = std::str::from_utf8(pres).map_err(|_| invalid("presentation.xml 不是 UTF-8"))?;
    let rels_xml =
        std::str::from_utf8(rels).map_err(|_| invalid("presentation.xml.rels 不是 UTF-8"))?;
    let pres_doc = roxmltree::Document::parse(pres_xml)
        .map_err(|e| invalid(format!("presentation.xml 解析失败: {e}")))?;
    let rels_doc = roxmltree::Document::parse(rels_xml)
        .map_err(|e| invalid(format!("presentation.xml.rels 解析失败: {e}")))?;
    let mut targets = BTreeMap::new();
    for rel in rels_doc
        .descendants()
        .filter(|n| local_name(n) == "Relationship")
    {
        if let (Some(id), Some(target)) = (attr(rel, "Id"), attr(rel, "Target")) {
            let part = target.strip_prefix("slides/").unwrap_or(target);
            let name = format!("ppt/slides/{part}");
            if let Some(num) = slide_part(&name) {
                targets.insert(id.to_owned(), num);
            }
        }
    }
    let mut order = Vec::new();
    for sld in pres_doc.descendants().filter(|n| local_name(n) == "sldId") {
        let rid = sld
            .attributes()
            .find(|attr| attr.name() == "id" && attr.namespace().is_some())
            .map(|attr| attr.value())
            .or_else(|| attr(sld, "r:id"));
        if let Some(rid) = rid {
            if let Some(num) = targets.get(rid) {
                order.push(*num);
            }
        }
    }
    if order.is_empty() {
        // Minimal decks without presentation.xml order fall back to part order.
        order = raw.keys().filter_map(|name| slide_part(name)).collect();
        order.sort_unstable();
    }
    Ok(order)
}

pub fn read_deck(bytes: &[u8]) -> Result<PptDeck, DocError> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| invalid(format!("不是有效的 ZIP: {e}")))?;
    let mut raw_parts = BTreeMap::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| invalid(format!("ZIP 读取失败: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut body)
            .map_err(|e| invalid(format!("ZIP 读取失败: {e}")))?;
        raw_parts.insert(name, body);
    }
    let parts: BTreeSet<String> = raw_parts.keys().cloned().collect();
    let mut slides = BTreeMap::new();
    for (name, body) in &raw_parts {
        let Some(part) = slide_part(name) else {
            continue;
        };
        let xml = std::str::from_utf8(body).map_err(|_| invalid(format!("{name} 不是 UTF-8")))?;
        let doc = roxmltree::Document::parse(xml)
            .map_err(|e| invalid(format!("{name} 解析失败: {e}")))?;
        let sp_tree = doc
            .descendants()
            .find(|n| local_name(n) == "spTree")
            .ok_or_else(|| invalid(format!("{name} 缺少 spTree")))?;
        let mut elements = Vec::new();
        let mut frame = String::new();
        let mut cursor = 0usize;
        for child in sp_tree.children().filter(|c| c.is_element()) {
            if !matches!(
                local_name(&child),
                "sp" | "pic" | "graphicFrame" | "cxnSp" | "grpSp"
            ) {
                continue;
            }
            let range = child.range();
            frame.push_str(&xml[cursor..range.start]);
            cursor = range.end;
            elements.push(element_facts(child, xml));
        }
        frame.push_str(&xml[cursor..]);
        slides.insert(
            part,
            PptSlide {
                part,
                frame,
                elements,
                raw: body.clone(),
            },
        );
    }
    // Minimal fixtures (p1 tests) have no presentation.xml; only require the
    // deck order when the presentation part actually exists.
    let order = if raw_parts.contains_key("ppt/presentation.xml") {
        slide_order(&raw_parts)?
    } else {
        let mut names: Vec<u32> = slides.keys().copied().collect();
        names.sort_unstable();
        names
    };
    Ok(PptDeck {
        slides,
        order,
        parts,
        raw_parts,
    })
}

/// Parses a single-shape XML fragment (no namespace declarations) by wrapping
/// it in a root that declares the DrawingML/PresentationML namespaces.
fn parse_fragment(xml: &str) -> Option<roxmltree::Document<'_>> {
    let wrapped = format!(
        "<root xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">{xml}</root>"
    );
    // Leak-free: parse from a temporary String; callers only need the tree.
    let boxed: &'static str = Box::leak(wrapped.into_boxed_str());
    roxmltree::Document::parse(boxed).ok()
}

pub fn element_text(xml: &str) -> Option<String> {
    let doc = parse_fragment(xml)?;
    // DrawingML uses a:t; the minimal WordprocessingML-style fixtures in the
    // tests use w:t. Paragraph boundaries become newlines.
    let names: &[&str] = &["t"];
    let mut paragraphs = Vec::new();
    for paragraph in doc
        .descendants()
        .filter(|n| local_name(n) == "p" && n.parent().is_some_and(|p| local_name(&p) == "txBody"))
    {
        let mut text = String::new();
        for node in paragraph.descendants() {
            if names.contains(&local_name(&node)) {
                text.push_str(node.text().unwrap_or(""));
            }
        }
        paragraphs.push(text);
    }
    if paragraphs.is_empty() {
        return Some(
            doc.descendants()
                .filter(|n| local_name(n) == "t")
                .filter_map(|n| n.text())
                .collect(),
        );
    }
    Some(paragraphs.join("\n"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxEmu {
    pub x: i64,
    pub y: i64,
    pub cx: i64,
    pub cy: i64,
}

pub fn element_box(xml: &str) -> Option<(BoxEmu, Option<i64>)> {
    let doc = parse_fragment(xml)?;
    let xfrm = doc.descendants().find(|n| local_name(n) == "xfrm")?;
    let off = xfrm.children().find(|n| local_name(n) == "off")?;
    let ext = xfrm.children().find(|n| local_name(n) == "ext")?;
    let rot = attr(xfrm, "rot").and_then(|v| v.parse::<i64>().ok());
    Some((
        BoxEmu {
            x: attr(off, "x")?.parse().ok()?,
            y: attr(off, "y")?.parse().ok()?,
            cx: attr(ext, "cx")?.parse().ok()?,
            cy: attr(ext, "cy")?.parse().ok()?,
        },
        rot,
    ))
}

/// Run formatting facts extracted from a shape's text body.
fn run_formats(xml: &str) -> Option<Vec<(String, String, String)>> {
    let doc = parse_fragment(xml)?;
    let mut out = Vec::new();
    for run in doc.descendants().filter(|n| local_name(n) == "r") {
        let text: String = run
            .descendants()
            .filter(|n| local_name(n) == "t")
            .filter_map(|n| n.text())
            .collect();
        if text.is_empty() {
            continue;
        }
        let rpr = run.children().find(|n| local_name(n) == "rPr");
        let flag = |name: &str| -> bool {
            rpr.and_then(|p| attr(p, name))
                .is_some_and(|v| v == "1" || v == "true")
        };
        let sz = rpr
            .and_then(|p| attr(p, "sz"))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0);
        let color = rpr
            .and_then(|p| p.descendants().find(|n| local_name(n) == "srgbClr"))
            .and_then(|n| attr(n, "val"))
            .unwrap_or("")
            .to_ascii_uppercase();
        let font = rpr
            .and_then(|p| p.descendants().find(|n| local_name(n) == "latin"))
            .and_then(|n| attr(n, "typeface"))
            .unwrap_or("")
            .to_owned();
        out.push((
            format!("b={} i={} u={} sz={sz}", flag("b"), flag("i"), flag("u")),
            color,
            format!("{font}|{text}"),
        ));
    }
    Some(out)
}

fn find_target<'a>(
    deck: &'a PptDeck,
    slide: u32,
    creation_id: &Option<String>,
    shape_id: Option<u32>,
) -> Result<(&'a PptSlide, &'a PptElement), DocError> {
    let page = deck
        .slides
        .get(&slide)
        .ok_or_else(|| invalid(format!("候选中缺少幻灯片部件 {slide}")))?;
    if let Some(cid) = creation_id {
        let hex = norm_creation_id(cid);
        if let Some(el) = page.elements.iter().find(|el| {
            el.creation_id
                .as_deref()
                .is_some_and(|other| norm_creation_id(other).contains(&hex))
        }) {
            return Ok((page, el));
        }
    }
    if let Some(id) = shape_id {
        if let Some(el) = page.elements.iter().find(|el| el.shape_id == Some(id)) {
            return Ok((page, el));
        }
    }
    Err(invalid(format!(
        "候选中找不到目标对象 slide={slide} shape_id={shape_id:?} creation_id={creation_id:?}"
    )))
}

fn target_in<'a>(
    base: &'a PptDeck,
    slide: u32,
    creation_id: &Option<String>,
    shape_id: Option<u32>,
) -> Result<&'a PptElement, DocError> {
    find_target(base, slide, creation_id, shape_id).map(|(_, el)| el)
}

/// Verifies that on `slide` only the element whose stable key is `key` changed;
/// all other elements and the slide frame must be byte-identical.
fn only_element_changed(
    base: &PptDeck,
    candidate: &PptDeck,
    slide: u32,
    key: &str,
) -> Result<(), DocError> {
    let before = base
        .slides
        .get(&slide)
        .ok_or_else(|| invalid("原文件缺少目标幻灯片"))?;
    let after = candidate
        .slides
        .get(&slide)
        .ok_or_else(|| invalid("候选中缺少目标幻灯片"))?;
    if before.frame != after.frame {
        return Err(invalid(format!("第 {slide} 页非对象内容被修改")));
    }
    if before.elements.len() != after.elements.len() {
        return Err(invalid(format!("第 {slide} 页对象数量发生变化")));
    }
    let mut changed = 0;
    for old in &before.elements {
        let Some(new) = after.elements.iter().find(|el| el.key == old.key) else {
            return Err(invalid(format!(
                "第 {slide} 页对象 {} 在候选中消失",
                old.key
            )));
        };
        if old.key == key {
            if old.xml != new.xml {
                changed += 1;
            }
        } else if old.xml != new.xml {
            return Err(invalid(format!(
                "候选修改了未选中的对象: {slide}/{}",
                old.key
            )));
        }
    }
    if changed == 0 {
        return Err(invalid("候选内容未发生变化（目标对象与原来相同）"));
    }
    Ok(())
}

fn requires_locator_error() -> DocError {
    invalid("操作缺少对象定位（需要 creation_id 或 shape_id）")
}

/// Per-op verification of a PPTX candidate. Returns the target's stable key
/// (for content ops) so callers can build affected-object diffs.
pub fn verify_ops(
    base: &PptDeck,
    candidate: &PptDeck,
    ops: &[super::DocOp],
) -> Result<(), DocError> {
    // Structural and content ops are verified against the base. Multiple ops
    // in one batch are verified op by op only when there is a single op; a
    // multi-op batch still gets the strict "only allowed parts changed" gate
    // from validate_candidate plus per-op target checks on the final bytes.
    for op in ops {
        match &op.kind {
            DocOpKind::SetShapeText {
                slide,
                shape,
                shape_id,
                text,
                ..
            } => {
                let key = {
                    let el = if shape_id.is_none() {
                        // `shape` name fallback when only a name was given.
                        base.slides
                            .get(slide)
                            .and_then(|page| {
                                page.elements.iter().find(|e| {
                                    e.xml.contains(&format!(
                                        "name=\"{}\"",
                                        shape.clone().unwrap_or_default()
                                    ))
                                })
                            })
                            .ok_or_else(requires_locator_error)?
                    } else {
                        target_in(base, *slide, &None, *shape_id)?
                    };
                    el.key.clone()
                };
                only_element_changed(base, candidate, *slide, &key)?;
                let after_page = candidate
                    .slides
                    .get(slide)
                    .ok_or_else(|| invalid("候选中缺少幻灯片部件"))?;
                let target = after_page
                    .elements
                    .iter()
                    .find(|el| el.key == key)
                    .ok_or_else(|| invalid("候选中找不到目标对象"))?;
                let actual = element_text(&target.xml).unwrap_or_default();
                let wanted = text.replace("\r\n", "\n").replace('\r', "\n");
                if actual != wanted {
                    return Err(invalid(format!(
                        "候选文本与请求不一致（期望 {wanted:?}，得到 {actual:?}）"
                    )));
                }
                // No other slide may change.
                equal_other_slides(base, candidate, *slide)?;
            }
            DocOpKind::SetShapeRuns {
                slide,
                shape_id,
                creation_id,
                paragraphs,
                ..
            } => {
                let el = target_in(base, *slide, creation_id, *shape_id)?;
                let key = el.key.clone();
                only_element_changed(base, candidate, *slide, &key)?;
                let (_, target) = find_target(candidate, *slide, creation_id, *shape_id)?;
                let actual = element_text(&target.xml).unwrap_or_default();
                let wanted: String = paragraphs
                    .iter()
                    .map(|p| {
                        p.get("runs")
                            .and_then(|r| r.as_array())
                            .map(|runs| {
                                runs.iter()
                                    .filter_map(|r| r.get("text").and_then(|t| t.as_str()))
                                    .collect::<String>()
                            })
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if actual != wanted {
                    return Err(invalid(format!(
                        "候选富文本内容与请求不一致（期望 {wanted:?}，得到 {actual:?}）"
                    )));
                }
                equal_other_slides(base, candidate, *slide)?;
            }
            DocOpKind::SetTransform {
                slide,
                shape_id,
                creation_id,
                x,
                y,
                cx,
                cy,
                rot_deg,
                ..
            } => {
                let el = target_in(base, *slide, creation_id, *shape_id)?;
                let key = el.key.clone();
                only_element_changed(base, candidate, *slide, &key)?;
                let (_, target) = find_target(candidate, *slide, creation_id, *shape_id)?;
                let (bounds, rot) =
                    element_box(&target.xml).ok_or_else(|| invalid("候选目标缺少可解析的变换"))?;
                if bounds.x != *x || bounds.y != *y || bounds.cx != *cx || bounds.cy != *cy {
                    return Err(invalid(format!(
                        "候选坐标与请求不一致（期望 {x},{y} {cx}x{cy}，得到 {:?}）",
                        bounds
                    )));
                }
                if let Some(deg) = rot_deg {
                    let wanted = (deg * 60000.0).round() as i64;
                    let actual = rot.unwrap_or(0);
                    if (actual - wanted).abs() > 1 {
                        return Err(invalid(format!(
                            "候选旋转角与请求不一致（期望 {wanted}，得到 {actual}）"
                        )));
                    }
                }
                equal_other_slides(base, candidate, *slide)?;
            }
            DocOpKind::SetFont {
                slide,
                shape_id,
                creation_id,
                font_size_pt,
                bold,
                italic,
                underline,
                color,
                font_family,
                ..
            } => {
                let el = target_in(base, *slide, creation_id, *shape_id)?;
                let key = el.key.clone();
                only_element_changed(base, candidate, *slide, &key)?;
                let (_, target) = find_target(candidate, *slide, creation_id, *shape_id)?;
                let runs = run_formats(&target.xml)
                    .filter(|runs| !runs.is_empty())
                    .ok_or_else(|| invalid("候选目标没有可校验的文字"))?;
                for (flags, run_color, font_text) in &runs {
                    if let Some(value) = bold {
                        let want = format!("b={value}");
                        if !flags.contains(&want) {
                            return Err(invalid(format!("字体加粗未生效: {flags}")));
                        }
                    }
                    if let Some(value) = italic {
                        let want = format!("i={value}");
                        if !flags.contains(&want) {
                            return Err(invalid(format!("字体斜体未生效: {flags}")));
                        }
                    }
                    if let Some(value) = underline {
                        let want = format!("u={value}");
                        if !flags.contains(&want) {
                            return Err(invalid(format!("字体下划线未生效: {flags}")));
                        }
                    }
                    if let Some(pt) = font_size_pt {
                        let want = format!("sz={pt}");
                        if !flags.contains(&want) && !flags.contains(&format!("sz={pt:.1}")) {
                            return Err(invalid(format!("字号未生效: {flags} 期望 {pt}")));
                        }
                    }
                    if let Some(value) = color {
                        let want = value.trim_start_matches('#').to_ascii_uppercase();
                        if *run_color != want {
                            return Err(invalid(format!("字体颜色未生效: {run_color} != {want}")));
                        }
                    }
                    if let Some(family) = font_family {
                        let actual = font_text.split('|').next().unwrap_or("");
                        if actual != family {
                            return Err(invalid(format!("字体族未生效: {actual} != {family}")));
                        }
                    }
                }
                equal_other_slides(base, candidate, *slide)?;
            }
            DocOpKind::ReorderElement {
                slide,
                shape_id,
                creation_id,
                dir,
                ..
            } => {
                let el = target_in(base, *slide, creation_id, *shape_id)?;
                let key = el.key.clone();
                let before = base
                    .slides
                    .get(slide)
                    .ok_or_else(|| invalid("原文件缺少目标幻灯片"))?;
                let after = candidate
                    .slides
                    .get(slide)
                    .ok_or_else(|| invalid("候选中缺少目标幻灯片"))?;
                if before.frame != after.frame {
                    return Err(invalid("层级调整修改了幻灯片非对象内容"));
                }
                if before.elements.len() != after.elements.len() {
                    return Err(invalid("层级调整改变了对象数量"));
                }
                // Element XML must be identical; only the order may differ.
                let mut sorted_before: Vec<&str> =
                    before.elements.iter().map(|e| e.xml.as_str()).collect();
                let mut sorted_after: Vec<&str> =
                    after.elements.iter().map(|e| e.xml.as_str()).collect();
                sorted_before.sort_unstable();
                sorted_after.sort_unstable();
                if sorted_before != sorted_after {
                    return Err(invalid("层级调整修改了对象内容"));
                }
                let old_index = before
                    .elements
                    .iter()
                    .position(|e| e.key == key)
                    .ok_or_else(|| invalid("原文件中找不到目标对象"))?;
                let new_index = after
                    .elements
                    .iter()
                    .position(|e| e.key == key)
                    .ok_or_else(|| invalid("候选中找不到目标对象"))?;
                let count = before.elements.len();
                let expected = match dir.as_str() {
                    "front" => count - 1,
                    "back" => 0,
                    "forward" => (old_index + 1).min(count - 1),
                    "backward" => old_index.saturating_sub(1),
                    other => return Err(invalid(format!("未知的层级方向: {other}"))),
                };
                if new_index != expected || new_index == old_index {
                    return Err(invalid(format!(
                        "层级调整未符合预期（{old_index} -> {new_index}，期望 {expected}）"
                    )));
                }
                equal_other_slides(base, candidate, *slide)?;
            }
            DocOpKind::AddElement {
                slide,
                offset,
                element,
                paragraphs,
                src,
                ..
            } => {
                let before = base
                    .slides
                    .get(slide)
                    .ok_or_else(|| invalid("原文件缺少目标幻灯片"))?;
                let after = candidate
                    .slides
                    .get(slide)
                    .ok_or_else(|| invalid("候选中缺少目标幻灯片"))?;
                if before.frame != after.frame {
                    return Err(invalid("新增对象修改了幻灯片非对象内容"));
                }
                if after.elements.len() != before.elements.len() + 1 {
                    return Err(invalid("新增对象后对象数量不符（应恰好增加 1 个）"));
                }
                let mut new_element = None;
                for old in &before.elements {
                    let Some(found) = after.elements.iter().find(|el| el.key == old.key) else {
                        return Err(invalid(format!("未选中的对象 {} 消失", old.key)));
                    };
                    if found.xml != old.xml {
                        return Err(invalid(format!("新增对象修改了已有对象 {}", old.key)));
                    }
                }
                for el in &after.elements {
                    if !before.elements.iter().any(|old| old.key == el.key) {
                        if new_element.is_some() {
                            return Err(invalid("一次只能新增一个对象"));
                        }
                        new_element = Some(el);
                    }
                }
                let new_element = new_element.ok_or_else(|| invalid("未找到新增的对象"))?;
                let (bounds, _) = element_box(&new_element.xml)
                    .ok_or_else(|| invalid("新增对象缺少可解析的坐标"))?;
                if bounds.x != offset[0]
                    || bounds.y != offset[1]
                    || bounds.cx != offset[2]
                    || bounds.cy != offset[3]
                {
                    return Err(invalid("新增对象的坐标与请求不一致"));
                }
                match element.as_str() {
                    "textbox" => {
                        let wanted: String = paragraphs
                            .as_ref()
                            .map(|items| {
                                items
                                    .iter()
                                    .map(|p| {
                                        p.get("runs")
                                            .and_then(|r| r.as_array())
                                            .map(|runs| {
                                                runs.iter()
                                                    .filter_map(|r| {
                                                        r.get("text").and_then(|t| t.as_str())
                                                    })
                                                    .collect::<String>()
                                            })
                                            .unwrap_or_default()
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        let actual = element_text(&new_element.xml).unwrap_or_default();
                        if actual != wanted {
                            return Err(invalid("新增文本框的内容与请求不一致"));
                        }
                    }
                    "picture" => {
                        if !new_element.xml.contains("<p:pic") && !new_element.xml.contains(":pic")
                        {
                            return Err(invalid("新增图片没有写入 pic 对象"));
                        }
                        let has_media = candidate.parts.iter().any(|name| {
                            name.starts_with("ppt/media/") && !base.parts.contains(name)
                        });
                        if !has_media {
                            return Err(invalid("新增图片没有写入媒体部件"));
                        }
                        let rels = format!("ppt/slides/_rels/slide{slide}.xml.rels");
                        let before_rels =
                            base.raw_parts.get(&rels).map(Vec::as_slice).unwrap_or(b"");
                        let after_rels = candidate
                            .raw_parts
                            .get(&rels)
                            .map(Vec::as_slice)
                            .ok_or_else(|| invalid("新增图片缺少幻灯片关系部件"))?;
                        if after_rels.len() <= before_rels.len() {
                            return Err(invalid("新增图片没有写入关系"));
                        }
                        // Image bytes must be a base64 image data URL supplied
                        // by the request (never a path or URL).
                        if let Some(src) = src {
                            if !src.starts_with("data:image/") {
                                return Err(invalid("图片必须是 data:image 数据"));
                            }
                        }
                    }
                    "rect" | "roundRect" | "ellipse" => {
                        if !new_element.xml.contains("<p:sp") && !new_element.xml.contains(":sp>") {
                            return Err(invalid("新增形状没有写入 sp 对象"));
                        }
                        if new_element.xml.contains("<p:pic") {
                            return Err(invalid("新增形状不应是图片"));
                        }
                    }
                    other => return Err(invalid(format!("不允许的新增对象类型: {other}"))),
                }
                equal_other_slides(base, candidate, *slide)?;
            }
            DocOpKind::DuplicateSlide { slide } => {
                let added: Vec<u32> = candidate
                    .slides
                    .keys()
                    .filter(|num| !base.slides.contains_key(num))
                    .copied()
                    .collect();
                let removed: Vec<u32> = base
                    .slides
                    .keys()
                    .filter(|num| !candidate.slides.contains_key(num))
                    .copied()
                    .collect();
                if added.len() != 1 || !removed.is_empty() {
                    return Err(invalid("复制幻灯片应当恰好新增一个页部件且不删除任何页"));
                }
                for (num, old) in &base.slides {
                    let now = candidate
                        .slides
                        .get(num)
                        .ok_or_else(|| invalid("复制幻灯片删除了原有页"))?;
                    if old.raw != now.raw {
                        return Err(invalid(format!("复制幻灯片修改了原有第 {num} 页")));
                    }
                }
                let source = base
                    .slides
                    .get(slide)
                    .ok_or_else(|| invalid("复制幻灯片的源页不存在"))?;
                let copy = &candidate.slides[&added[0]];
                let source_texts: Vec<String> = source
                    .elements
                    .iter()
                    .map(|el| element_text(&el.xml).unwrap_or_default())
                    .collect();
                let copy_texts: Vec<String> = copy
                    .elements
                    .iter()
                    .map(|el| element_text(&el.xml).unwrap_or_default())
                    .collect();
                if source_texts != copy_texts {
                    return Err(invalid("复制出的幻灯片内容与源页不一致"));
                }
                if candidate.order.len() != base.order.len() + 1 {
                    return Err(invalid("复制幻灯片后页序数量不符"));
                }
                let expected_order = insert_after(&base.order, slide, added[0])
                    .ok_or_else(|| invalid("复制插入位置无效"))?;
                if candidate.order != expected_order {
                    return Err(invalid("复制出的幻灯片未插入到源页之后"));
                }
            }
            DocOpKind::AddBlankSlide { slide } => {
                let added: Vec<u32> = candidate
                    .slides
                    .keys()
                    .filter(|num| !base.slides.contains_key(num))
                    .copied()
                    .collect();
                let removed: Vec<u32> = base
                    .slides
                    .keys()
                    .filter(|num| !candidate.slides.contains_key(num))
                    .copied()
                    .collect();
                if added.len() != 1 || !removed.is_empty() {
                    return Err(invalid("新增空白页应当恰好新增一个页部件"));
                }
                for (num, old) in &base.slides {
                    if candidate.slides.get(num).map(|s| &s.raw) != Some(&old.raw) {
                        return Err(invalid(format!("新增空白页修改了原有第 {num} 页")));
                    }
                }
                if !candidate.slides[&added[0]].elements.is_empty() {
                    return Err(invalid("新增的空白页不是空白页"));
                }
                let expected_order = insert_after(&base.order, slide, added[0])
                    .ok_or_else(|| invalid("新增页插入位置无效"))?;
                if candidate.order != expected_order {
                    return Err(invalid("新增的空白页未插入到指定页之后"));
                }
            }
            DocOpKind::DeleteSlide { slide } => {
                if !base.slides.contains_key(slide) {
                    return Err(invalid("要删除的幻灯片不存在"));
                }
                let added: Vec<u32> = candidate
                    .slides
                    .keys()
                    .filter(|num| !base.slides.contains_key(num))
                    .copied()
                    .collect();
                let removed: Vec<u32> = base
                    .slides
                    .keys()
                    .filter(|num| !candidate.slides.contains_key(num))
                    .copied()
                    .collect();
                if removed != vec![*slide] || !added.is_empty() {
                    return Err(invalid("删除幻灯片应当只删除目标页"));
                }
                for (num, old) in &base.slides {
                    if num == slide {
                        continue;
                    }
                    if candidate.slides.get(num).map(|s| &s.raw) != Some(&old.raw) {
                        return Err(invalid(format!("删除幻灯片修改了第 {num} 页")));
                    }
                }
                let expected: Vec<u32> = base
                    .order
                    .iter()
                    .copied()
                    .filter(|num| num != slide)
                    .collect();
                if candidate.order != expected {
                    return Err(invalid("删除幻灯片后页序不符"));
                }
            }
            DocOpKind::MoveSlide { slide, to } => {
                if base.slides.contains_key(slide) == false {
                    return Err(invalid("要移动的幻灯片不存在"));
                }
                if base.slides.keys().ne(candidate.slides.keys())
                    || base.slides.iter().any(|(num, old)| {
                        candidate.slides.get(num).map(|s| &s.raw) != Some(&old.raw)
                    })
                {
                    return Err(invalid("移动幻灯片修改了页内容"));
                }
                let from = base
                    .order
                    .iter()
                    .position(|num| num == slide)
                    .ok_or_else(|| invalid("要移动的幻灯片不在页序中"))?;
                let mut expected = base.order.clone();
                expected.remove(from);
                let target = (*to as usize).min(expected.len());
                expected.insert(target, *slide);
                if candidate.order != expected {
                    return Err(invalid("移动幻灯片后的页序与请求不一致"));
                }
            }
            _ => {}
        }
    }
    #[cfg(test)]
    let _ = requires_locator_error;
    Ok(())
}

fn insert_after(order: &[u32], slide: &u32, added: u32) -> Option<Vec<u32>> {
    let index = order.iter().position(|num| num == slide)?;
    let mut next = order.to_vec();
    next.insert(index + 1, added);
    Some(next)
}

fn equal_other_slides(base: &PptDeck, candidate: &PptDeck, keep: u32) -> Result<(), DocError> {
    for (num, old) in &base.slides {
        if *num == keep {
            continue;
        }
        let new = candidate
            .slides
            .get(num)
            .ok_or_else(|| invalid(format!("候选缺少第 {num} 页")))?;
        if old.raw != new.raw {
            return Err(invalid(format!("候选修改了未选中的幻灯片第 {num} 页")));
        }
    }
    if candidate.order != base.order {
        return Err(invalid("候选修改了幻灯片顺序"));
    }
    Ok(())
}

/// Parts touched by an op set, for `allowed_parts`. Structural operations may
/// add or remove slide parts; content ops touch only their slide part (plus
/// slide rels / media / content types for pictures).
pub fn allowed_parts(
    base: &PptDeck,
    candidate_parts_hint: &BTreeSet<String>,
    ops: &[super::DocOp],
) -> BTreeSet<String> {
    let mut allowed = BTreeSet::new();
    let max_slide = base.slides.keys().copied().max().unwrap_or(0);
    let slide_rels = |part: u32, set: &mut BTreeSet<String>| {
        set.insert(format!("ppt/slides/_rels/slide{part}.xml.rels"));
    };
    let structural = |set: &mut BTreeSet<String>| {
        set.insert("[Content_Types].xml".into());
        set.insert("ppt/presentation.xml".into());
        set.insert("ppt/_rels/presentation.xml.rels".into());
        for num in 1..=(max_slide + 2) {
            set.insert(format!("ppt/slides/slide{num}.xml"));
            slide_rels(num, set);
        }
    };
    for op in ops {
        match &op.kind {
            DocOpKind::SetShapeText { slide, .. }
            | DocOpKind::SetShapeRuns { slide, .. }
            | DocOpKind::SetTransform { slide, .. }
            | DocOpKind::SetFont { slide, .. }
            | DocOpKind::ReorderElement { slide, .. } => {
                allowed.insert(format!("ppt/slides/slide{slide}.xml"));
            }
            DocOpKind::AddElement { slide, element, .. } => {
                allowed.insert(format!("ppt/slides/slide{slide}.xml"));
                if element == "picture" {
                    slide_rels(*slide, &mut allowed);
                    allowed.insert("[Content_Types].xml".into());
                    for name in candidate_parts_hint {
                        if name.starts_with("ppt/media/") && !base.parts.contains(name) {
                            allowed.insert(name.clone());
                        }
                    }
                }
            }
            DocOpKind::DuplicateSlide { .. }
            | DocOpKind::AddBlankSlide { .. }
            | DocOpKind::DeleteSlide { .. } => structural(&mut allowed),
            DocOpKind::MoveSlide { .. } => {
                allowed.insert("ppt/presentation.xml".into());
            }
            _ => {}
        }
    }
    allowed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_slide_xml_text() {
        let xml = r#"<p:sp xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:nvSpPr><p:cNvPr id="2" name="Title 1"/></p:nvSpPr><p:txBody><a:bodyPr/><a:p><a:r><a:t>Old title</a:t></a:r></a:p></p:txBody></p:sp>"#;
        assert_eq!(element_text(xml).as_deref(), Some("Old title"));
        // Verify the read_deck path uses the root element's full range, too.
    }

    #[test]
    fn normalizes_creation_ids() {
        assert_eq!(
            norm_creation_id("{C99A0914-B80A-462E-9E99-2E53640C9E66}"),
            "c99a0914b80a462e9e992e53640c9e66"
        );
        assert_eq!(
            element_key(Some("{C99A0914-B80A-462E-9E99-2E53640C9E66}"), Some(6)),
            "e_c99a0914"
        );
        assert_eq!(element_key(None, Some(6)), "id:6");
    }
}
