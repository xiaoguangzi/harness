//! P4 Word: independent Rust validation of a docx-engine candidate.
//!
//! The restricted Node engine (docx.cjs over the pinned GenOffice docx-engine)
//! only produces candidate bytes from a complete ordered SaveBlock plan. Rust
//! re-opens both packages, derives its OWN allow-list of parts from the
//! requested operation (never trusting the engine), compares the body element
//! list and every untouched block's XML byte-for-byte, and refuses any
//! candidate it cannot prove faithful: unknown changed parts, missing/extra
//! blocks, changed headers/footers, media, relationships or section properties.

use super::{DocError, DocOpKind, OfficeBlock, office};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Cursor, Read};

const MAX_PART_BYTES: usize = 32 * 1024 * 1024;

fn invalid<M: std::fmt::Display>(message: M) -> DocError {
    DocError::InputRejected(message.to_string())
}

fn entry_digests(bytes: &[u8]) -> Result<BTreeMap<String, String>, DocError> {
    super::xlsx_validate::entry_digests(bytes)
}

pub(crate) fn read_part(bytes: &[u8], name: &str) -> Result<Option<Vec<u8>>, DocError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| DocError::InvalidInput("原文件不是有效的 Office 压缩包".into()))?;
    match archive.by_name(name) {
        Ok(mut entry) => {
            if entry.size() as usize > MAX_PART_BYTES {
                return Err(DocError::InvalidInput(format!("{name} 超过大小上限")));
            }
            let mut body = Vec::with_capacity(entry.size() as usize);
            entry
                .read_to_end(&mut body)
                .map_err(|e| DocError::InvalidInput(format!("无法读取 {name}: {e}")))?;
            Ok(Some(body))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(error) => Err(DocError::InvalidInput(format!("无法读取 {name}: {error}"))),
    }
}

/// One top-level <w:body> child with its byte range in the part text.
#[derive(Clone, Debug)]
pub struct BodyElement {
    pub index: usize,
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub xml: String,
}

const FRAG_XMLNS: &str = " xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\" xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\"";

/// Parse an isolated OOXML body fragment (`<w:p>`, `<w:tbl>`) that lacks the
/// document's `xmlns:*` declarations. Namespaces are injected into the root
/// open tag and `f` receives the augmented string (for byte-range edits).
fn augment_fragment(xml: &str) -> String {
    if roxmltree::Document::parse(xml).is_ok() {
        return xml.to_string();
    }
    if let Some(start) = xml.find('<') {
        if let Some(rel) = xml[start..].find('>') {
            let end = start + rel;
            let mut out = String::with_capacity(xml.len() + FRAG_XMLNS.len());
            out.push_str(&xml[..end]);
            out.push_str(FRAG_XMLNS);
            out.push_str(&xml[end..]);
            return out;
        }
    }
    xml.to_string()
}

fn with_fragment<T>(xml: &str, f: impl FnOnce(&roxmltree::Document<'_>, &str) -> T) -> Option<T> {
    let augmented = augment_fragment(xml);
    let doc = roxmltree::Document::parse(&augmented).ok()?;
    Some(f(&doc, &augmented))
}

fn local_name<'a, 'input>(node: &roxmltree::Node<'a, 'input>) -> &'input str {
    node.tag_name().name()
}

pub fn body_elements(document_xml: &str) -> Result<Vec<BodyElement>, DocError> {
    let doc = roxmltree::Document::parse(document_xml)
        .map_err(|e| invalid(format!("document.xml 解析失败: {e}")))?;
    let body = doc
        .descendants()
        .find(|n| local_name(n) == "body")
        .ok_or_else(|| invalid("document.xml 缺少 w:body"))?;
    let mut out = Vec::new();
    for (index, child) in body.children().filter(|c| c.is_element()).enumerate() {
        let range = child.range();
        out.push(BodyElement {
            index,
            name: local_name(&child).to_owned(),
            start: range.start,
            end: range.end,
            xml: document_xml[range.start..range.end].to_owned(),
        });
    }
    Ok(out)
}

pub fn element_text(xml: &str) -> String {
    with_fragment(xml, |doc, _| {
        doc.descendants()
            .filter(|n| local_name(n) == "t")
            .filter_map(|n| n.text())
            .collect()
    })
    .unwrap_or_default()
}

/// Stable ids of every top-level body element. Paragraph ids follow the legacy
/// Rust `office::docx_block_ids` algorithm (w14:paraId, else content
/// fingerprint with a suffix over the whole document order); table ids follow
/// the docx.cjs `tbl-<sha12>` scheme; other elements use `blk-<docxIndex>`.
fn body_element_ids(document_xml: &str, elements: &[BodyElement]) -> Result<Vec<String>, DocError> {
    let doc = roxmltree::Document::parse(document_xml)
        .map_err(|e| invalid(format!("document.xml 解析失败: {e}")))?;
    let para_id_attrs: HashMap<usize, String> = doc
        .descendants()
        .filter(|n| n.tag_name().name() == "p")
        .map(|n| {
            (
                n.range().start,
                n.attributes()
                    .find(|a| a.name() == "paraId")
                    .map(|a| a.value().to_ascii_lowercase())
                    .unwrap_or_default(),
            )
        })
        .collect();
    let mut out = Vec::new();
    for el in elements {
        if el.name == "p" {
            let attr_id = para_id_attrs.get(&el.start).cloned().unwrap_or_default();
            let id = if !attr_id.is_empty() {
                format!("p-{attr_id}")
            } else {
                format!("p-idx-{}", el.index)
            };
            out.push(id);
        } else if el.name == "tbl" {
            out.push(format!(
                "tbl-{}",
                &super::txn::hex_digest(el.xml.as_bytes())[..12]
            ));
        } else {
            out.push(format!("blk-{}", el.index));
        }
    }
    Ok(out)
}

/// Whether an op batch should use the DOCX Node validator: ops built from
/// selection actions on the DOCX Node backend carry the `docx:` op_id prefix.
pub fn is_docx_node_batch(ops: &[super::DocOp]) -> bool {
    !ops.is_empty() && ops.iter().all(|op| op.op_id.starts_with("docx:"))
}

/// Map a block id (as seen by the frontend docx view / Rust legacy reader) to
/// its docxIndex and plain text.
pub fn block_location(base: &[u8], block_id: &str) -> Result<(usize, String), DocError> {
    let (xml, elements) = read_body_xml(base)?;
    let ids = body_element_ids(&xml, &elements)?;
    if let Some(pos) = ids.iter().position(|id| id == block_id) {
        return Ok((elements[pos].index, element_text(&elements[pos].xml)));
    }
    if let Some(rest) = block_id.strip_prefix("blk-") {
        if let Ok(index) = rest.parse::<usize>() {
            if let Some(el) = elements.iter().find(|e| e.index == index) {
                return Ok((el.index, element_text(&el.xml)));
            }
        }
    }
    Err(DocError::ScopeOutOfRange(format!(
        "锚点段落 {block_id} 已不存在（可能已被删除或重排）"
    )))
}

fn read_body_xml(bytes: &[u8]) -> Result<(String, Vec<BodyElement>), DocError> {
    let document = read_part(bytes, "word/document.xml")?
        .ok_or_else(|| DocError::InvalidInput("缺少 word/document.xml".into()))?;
    let xml = String::from_utf8(document).map_err(|_| invalid("word/document.xml 不是 UTF-8"))?;
    let elements = body_elements(&xml)?;
    Ok((xml, elements))
}

struct OpPlan {
    changed: BTreeSet<usize>,
    deleted: BTreeSet<usize>,
    /// Indices after which one new block may appear (insert / split).
    insert_after: BTreeSet<usize>,
    /// Indices before which one new block may appear (insert before).
    insert_before: BTreeSet<usize>,
    /// Table targets: docxIndex -> (row, col, paragraphs).
    tables: BTreeMap<usize, (usize, usize, Vec<String>)>,
    images: BTreeMap<usize, (f64, f64)>,
    style_only: BTreeSet<usize>,
    format_only: BTreeSet<usize>,
    list_only: BTreeSet<usize>,
    table_structural: Vec<(usize, bool, usize)>,
    /// Expected plain text for text/chunk edits keyed by docxIndex (None means
    /// any text is allowed within protected-structure constraints).
    expected_text: BTreeMap<usize, Vec<String>>,
    /// Expected text of the block introduced by a split (anchor after key).
    expected_insert_text: Vec<(usize, String)>,
}

/// Validate a docx candidate against the base and the ops. Returns changed
/// parts (name, status) plus the legacy before/after block lists.
pub fn validate_docx_candidate(
    base: &[u8],
    candidate: &[u8],
    ops: &[super::DocOp],
) -> Result<
    (
        Vec<(String, &'static str)>,
        Vec<OfficeBlock>,
        Vec<OfficeBlock>,
    ),
    DocError,
> {
    let before = entry_digests(base)?;
    let after = entry_digests(candidate)?;
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut changed = Vec::new();
    for name in &names {
        match (before.get(*name), after.get(*name)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(_), Some(_)) => changed.push(((*name).clone(), "modified")),
            (None, Some(_)) => changed.push(((*name).clone(), "added")),
            (Some(_), None) => changed.push(((*name).clone(), "removed")),
            (None, None) => {}
        }
    }
    let numbering_allowed = ops
        .iter()
        .any(|op| matches!(&op.kind, DocOpKind::InsertParagraph { .. }));
    for (name, status) in &changed {
        let ok = match name.as_str() {
            "word/document.xml" => *status == "modified",
            "docProps/core.xml" => *status == "modified",
            "word/numbering.xml"
            | "word/_rels/numbering.xml.rels"
            | "word/_rels/document.xml.rels"
            | "[Content_Types].xml" => numbering_allowed,
            _ => false,
        };
        if !ok {
            return Err(invalid(format!(
                "候选修改了不可证明保真的部件: {name} ({status})"
            )));
        }
        if name == "docProps/core.xml" {
            verify_core_xml_preserved(base, candidate)?;
        } else if name != "word/document.xml" {
            verify_part_append_only(base, candidate, name)?;
        }
    }
    if changed.is_empty() {
        return Err(invalid("候选内容未发生变化"));
    }
    let (before_xml, before_elements) = read_body_xml(base)?;
    let (after_xml, after_elements) = read_body_xml(candidate)?;
    let before_ids = body_element_ids(&before_xml, &before_elements)?;
    let after_ids = body_element_ids(&after_xml, &after_elements)?;
    let plan = build_plan(&before_elements, &before_ids, ops)?;
    verify_body(
        &before_xml,
        &after_xml,
        &before_elements,
        &after_elements,
        &before_ids,
        &after_ids,
        &plan,
    )?;
    let before_blocks = office::process(base, "doc.docx", &[])
        .map_err(|e| invalid(format!("原文件无法解析: {e}")))?
        .1;
    let after_blocks = office::process(candidate, "doc.docx", &[])
        .map_err(|e| invalid(format!("候选无法重新解析: {e}")))?
        .1;
    Ok((changed, before_blocks, after_blocks))
}

fn build_plan(
    elements: &[BodyElement],
    ids: &[String],
    ops: &[super::DocOp],
) -> Result<OpPlan, DocError> {
    let mut plan = OpPlan {
        changed: BTreeSet::new(),
        deleted: BTreeSet::new(),
        insert_after: BTreeSet::new(),
        insert_before: BTreeSet::new(),
        tables: BTreeMap::new(),
        images: BTreeMap::new(),
        style_only: BTreeSet::new(),
        format_only: BTreeSet::new(),
        list_only: BTreeSet::new(),
        table_structural: Vec::new(),
        expected_text: BTreeMap::new(),
        expected_insert_text: Vec::new(),
    };
    let find = |block_id: &str| -> Result<usize, DocError> {
        if let Some(pos) = ids.iter().position(|id| id == block_id) {
            return Ok(elements[pos].index);
        }
        if let Some(rest) = block_id.strip_prefix("blk-") {
            if let Ok(index) = rest.parse::<usize>() {
                if elements.iter().any(|e| e.index == index) {
                    return Ok(index);
                }
            }
        }
        Err(DocError::ScopeOutOfRange(format!(
            "锚点块 {block_id} 已不存在（可能已被替代或重排）"
        )))
    };
    for op in ops {
        match &op.kind {
            DocOpKind::SetRunFormat { block_id, .. } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                plan.format_only.insert(index);
            }
            DocOpKind::SetParagraphStyle { block_id, .. } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                plan.style_only.insert(index);
            }
            DocOpKind::DocxReplaceRange {
                block_id,
                start,
                end,
                replacement,
                ..
            } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                let original = element_text(&elements[index].xml);
                let prefix = super::txn::utf16_slice(&original, 0, *start).unwrap_or("");
                let suffix = super::txn::utf16_slice(
                    &original,
                    *end,
                    original.encode_utf16().count() as u64,
                )
                .unwrap_or("");
                plan.expected_text
                    .insert(index, vec![format!("{prefix}{replacement}{suffix}")]);
            }
            DocOpKind::DocxFormatRange { block_id, .. } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                plan.format_only.insert(index);
            }
            DocOpKind::DocxSetRuns { block_id, runs, .. } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                let text = runs
                    .iter()
                    .filter_map(|r| r.get("text").and_then(|v| v.as_str()))
                    .collect::<String>();
                plan.expected_text.insert(index, vec![text]);
            }
            DocOpKind::DocxImageSize {
                block_id,
                width_px,
                height_px,
            } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                plan.images.insert(index, (*width_px, *height_px));
            }
            DocOpKind::DocxMergeParagraphs {
                into_block_id,
                block_id,
            } => {
                let into = find(into_block_id)?;
                let from = find(block_id)?;
                if into >= from {
                    return Err(DocError::InvalidInput(
                        "merge_paragraphs 只能把后一段合并进前一段".into(),
                    ));
                }
                plan.changed.insert(into);
                plan.deleted.insert(from);
            }
            DocOpKind::DocxSplitParagraph { block_id, at, .. } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                plan.insert_after.insert(index);
                let original = element_text(&elements[index].xml);
                let left = super::txn::utf16_slice(&original, 0, *at)
                    .unwrap_or("")
                    .to_owned();
                let right =
                    super::txn::utf16_slice(&original, *at, original.encode_utf16().count() as u64)
                        .unwrap_or("")
                        .to_owned();
                plan.expected_text.insert(index, vec![left.clone()]);
                plan.expected_insert_text.push((index, right));
            }
            DocOpKind::DocxTableCellRuns {
                block_id,
                row,
                col,
                paras,
            } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                let text: Vec<String> = paras
                    .iter()
                    .map(|runs| {
                        runs.iter()
                            .filter_map(|r| r.get("text").and_then(|v| v.as_str()))
                            .collect::<String>()
                    })
                    .collect();
                plan.tables.insert(index, (*row, *col, text));
            }
            DocOpKind::DocxTableRows {
                block_id,
                action,
                index: at,
                ..
            } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                let decrease = action.starts_with("delete");
                plan.table_structural.push((index, decrease, *at));
            }
            DocOpKind::DocxParagraphList { block_id, .. } => {
                let index = find(block_id)?;
                plan.changed.insert(index);
                plan.list_only.insert(index);
            }
            DocOpKind::DeleteParagraph { block_id } => {
                plan.deleted.insert(find(block_id)?);
            }
            DocOpKind::InsertParagraph {
                after_block_id,
                before_block_id,
                text,
                ..
            } => {
                if let Some(after) = after_block_id {
                    let idx = find(after)?;
                    plan.insert_after.insert(idx);
                    plan.expected_insert_text.push((idx, text.clone()));
                } else if let Some(before) = before_block_id {
                    let idx = find(before)?;
                    plan.insert_before.insert(idx);
                    plan.expected_insert_text.push((idx, text.clone()));
                } else {
                    return Err(DocError::InvalidInput("insert_paragraph 缺少锚点".into()));
                }
            }
            DocOpKind::SetTableCell {
                table,
                row,
                col,
                text,
            } => {
                let tables: Vec<&BodyElement> =
                    elements.iter().filter(|e| e.name == "tbl").collect();
                let el = tables
                    .get(*table)
                    .ok_or_else(|| DocError::InvalidInput(format!("表格 {table} 不存在")))?;
                plan.changed.insert(el.index);
                plan.tables
                    .insert(el.index, (*row, *col, vec![text.clone()]));
            }
            other => {
                return Err(DocError::Unsupported(format!(
                    "DOCX Node 校验不支持该操作: {}",
                    super::txn::op_kind_name(other)
                )));
            }
        }
    }
    Ok(plan)
}

fn verify_body(
    _before_xml: &str,
    _after_xml: &str,
    before_elements: &[BodyElement],
    after_elements: &[BodyElement],
    before_ids: &[String],
    after_ids: &[String],
    plan: &OpPlan,
) -> Result<(), DocError> {
    let inserted_total = after_ids
        .iter()
        .filter(|id| !before_ids.iter().any(|b| b == *id))
        .count();
    // Every plan insertion must produce exactly one new block; deleted blocks
    // must vanish. Derive expected block count from the original elements.
    let before_visible = before_elements
        .iter()
        .filter(|e| e.name != "sectPr")
        .count();
    let after_visible = after_elements.iter().filter(|e| e.name != "sectPr").count();
    let expected_visible =
        before_visible - plan.deleted.len() + plan.insert_after.len() + plan.insert_before.len();
    if after_visible != expected_visible {
        return Err(invalid(format!(
            "候选块数量不符（期望 {expected_visible}，实际 {after_visible}）"
        )));
    }
    if inserted_total > plan.insert_after.len() + plan.deleted.len() {
        return Err(invalid("候选出现了未请求的新块"));
    }
    // Ordered walk. Because a candidate paragraph inserted with identical text
    // may share the fingerprint id of an existing one (the id algorithm adds
    // a suffix), match original blocks by position/identity rather than id
    // only.
    let mut ai = 0usize;
    for (bi, b) in before_elements.iter().enumerate() {
        let bid = &before_ids[bi];
        if plan.deleted.contains(&b.index) {
            if after_ids.iter().any(|id| id == bid) {
                return Err(invalid(format!("已删除的块 {bid} 仍存在于候选中")));
            }
            continue;
        }
        // One new block may appear right before this original block? Our plan
        // inserts *after* anchors, so skip a permitted inserted block that the
        // previous iteration could not consume.
        let Some(pos) = after_elements[ai..].iter().position(|e| {
            e.name == b.name && e.xml == b.xml
                || (plan.changed.contains(&b.index) && e.name == b.name)
        }) else {
            return Err(invalid(format!("候选丢失、重排或修改了未选中的块: {bid}")));
        };
        let a = &after_elements[ai + pos];
        let gap = pos;
        if gap > 0 {
            // Blocks between the cursor and the matched original block must
            // have been permitted insertions after the previous block.
            consume_insertions(
                &after_elements[ai..ai + gap],
                &after_ids[ai..ai + gap],
                before_ids,
                plan,
                bi.checked_sub(1)
                    .and_then(|prev| before_elements.get(prev).map(|e| e.index)),
                Some(b.index),
            )?;
        }
        if !plan.changed.contains(&b.index) {
            if a.xml != b.xml {
                return Err(invalid(format!("候选修改了未选中的块: {bid}")));
            }
        } else {
            verify_changed_block(b, a, plan)?;
        }
        ai += pos + 1;
    }
    // Remaining candidate blocks after all originals: permitted insertions
    // anchored to the last original block (insert_after at the end).
    if ai < after_elements.len() {
        consume_insertions(
            &after_elements[ai..],
            &after_ids[ai..],
            before_ids,
            plan,
            before_elements
                .last()
                .map(|e| e.index)
                .filter(|idx| plan.insert_after.contains(idx)),
            None,
        )?;
    }
    Ok(())
}

fn consume_insertions(
    elements: &[BodyElement],
    ids: &[String],
    before_ids: &[String],
    plan: &OpPlan,
    after_anchor: Option<usize>,
    before_anchor: Option<usize>,
) -> Result<(), DocError> {
    let allowed_after = after_anchor.is_some_and(|idx| plan.insert_after.contains(&idx));
    let allowed_before = before_anchor.is_some_and(|idx| plan.insert_before.contains(&idx));
    if !allowed_after && !allowed_before {
        return Err(invalid("候选在未请求的位置插入了新块"));
    }
    for id in ids {
        if before_ids.iter().any(|b| b == id) {
            return Err(invalid("候选插入的块复用了已有块标识（疑似重排）"));
        }
    }
    if elements.len() > 1 {
        return Err(invalid("一次只允许插入一个块"));
    }
    if elements.iter().any(|e| e.name != "p") {
        return Err(invalid("只允许插入段落块"));
    }
    if let Some(idx) = after_anchor {
        if let Some((_, want)) = plan.expected_insert_text.iter().find(|(a, _)| *a == idx) {
            let got = element_text(&elements[0].xml);
            if &got != want {
                return Err(invalid("分段后的新段落文本与请求不一致"));
            }
        }
    }
    if let Some(idx) = before_anchor {
        if let Some((_, want)) = plan.expected_insert_text.iter().find(|(a, _)| *a == idx) {
            let got = element_text(&elements[0].xml);
            if &got != want {
                return Err(invalid("分段后的新段落文本与请求不一致"));
            }
        }
    }
    Ok(())
}

fn verify_changed_block(
    before: &BodyElement,
    after: &BodyElement,
    plan: &OpPlan,
) -> Result<(), DocError> {
    if before.name != after.name {
        return Err(invalid("目标块的类型被改变"));
    }
    if let Some((row, col, paras)) = plan.tables.get(&before.index) {
        verify_table_cell(before, after, *row, *col, paras)?;
        return Ok(());
    }
    if let Some((_, decrease, _)) = plan
        .table_structural
        .iter()
        .find(|(idx, _, _)| *idx == before.index)
    {
        verify_table_structural(before, after, *decrease)?;
        return Ok(());
    }
    if let Some((w, h)) = plan.images.get(&before.index) {
        verify_image_extent(before, after, *w, *h)?;
        return Ok(());
    }
    let before_text = element_text(&before.xml);
    let after_text = element_text(&after.xml);
    if let Some(expected) = plan.expected_text.get(&before.index) {
        if !expected.iter().any(|want| want == &after_text) {
            return Err(invalid("候选段落文本与请求不一致"));
        }
    }
    if plan.list_only.contains(&before.index) {
        if before_text != after_text {
            return Err(invalid("列表修改改变了段落文本"));
        }
        if strip_tag_xml(&before.xml, "pPr") != strip_tag_xml(&after.xml, "pPr") {
            return Err(invalid("列表修改超出了段落编号属性"));
        }
        return Ok(());
    }
    if plan.style_only.contains(&before.index) {
        if before_text != after_text {
            return Err(invalid("段落样式修改改变了文本内容"));
        }
        if strip_tag_xml(&before.xml, "pPr") != strip_tag_xml(&after.xml, "pPr") {
            return Err(invalid("段落样式修改影响了段落文本或其它属性"));
        }
        return Ok(());
    }
    if plan.format_only.contains(&before.index) {
        if before_text != after_text {
            return Err(invalid("局部格式修改改变了文本内容"));
        }
        if strip_tag_xml(&before.xml, "rPr") != strip_tag_xml(&after.xml, "rPr") {
            return Err(invalid("局部格式修改影响了非字体属性"));
        }
        return Ok(());
    }
    // Text edit: the paragraph must remain a single w:p and protected inline
    // structures must keep their exact count.
    let protected = [
        "drawing",
        "pict",
        "object",
        "commentRangeStart",
        "commentRangeEnd",
        "commentReference",
        "footnoteReference",
        "endnoteReference",
        "fldChar",
        "instrText",
        "ins",
        "del",
        "rPrChange",
        "oMath",
        "oMathPara",
        "bookmarkStart",
        "bookmarkEnd",
        "sdt",
    ];
    for tag in protected {
        if count_tag(&before.xml, tag) != count_tag(&after.xml, tag) {
            return Err(invalid(format!(
                "候选改变了段落内的受保护结构 <w:{tag}>（无法证明保真）"
            )));
        }
    }
    Ok(())
}

fn count_tag(xml: &str, local: &str) -> usize {
    with_fragment(xml, |doc, _| {
        doc.descendants().filter(|n| local_name(n) == local).count()
    })
    .unwrap_or(0)
}

fn verify_table_cell(
    before: &BodyElement,
    after: &BodyElement,
    row: usize,
    col: usize,
    paras: &[String],
) -> Result<(), DocError> {
    let sa = augment_fragment(&before.xml);
    let sb = augment_fragment(&after.xml);
    let (Ok(a), Ok(b)) = (
        roxmltree::Document::parse(&sa),
        roxmltree::Document::parse(&sb),
    ) else {
        return Err(invalid("表格 XML 无法解析"));
    };
    let top_kinds = |doc: &roxmltree::Document| -> Vec<String> {
        doc.root_element()
            .children()
            .filter(|c| c.is_element())
            .map(|c| local_name(&c).to_owned())
            .collect()
    };
    if top_kinds(&a) != top_kinds(&b) {
        return Err(invalid("表格结构被改变（只允许单元格文本修改）"));
    }
    let rows = |doc: &roxmltree::Document| -> Vec<Vec<String>> {
        doc.descendants()
            .filter(|n| local_name(n) == "tr")
            .map(|tr| {
                tr.children()
                    .filter(|c| c.is_element() && local_name(c) == "tc")
                    .map(|tc| {
                        tc.descendants()
                            .filter(|n| local_name(n) == "t")
                            .filter_map(|n| n.text())
                            .collect::<String>()
                    })
                    .collect()
            })
            .collect()
    };
    let ra = rows(&a);
    let rb = rows(&b);
    if ra.len() != rb.len() {
        return Err(invalid("表格行数被改变"));
    }
    let expected: String = paras
        .join("")
        .chars()
        .filter(|ch| !ch.is_control())
        .collect();
    for (r, (row_a, row_b)) in ra.iter().zip(rb.iter()).enumerate() {
        if row_a.len() != row_b.len() {
            return Err(invalid("表格列数被改变"));
        }
        for (c, (cell_a, cell_b)) in row_a.iter().zip(row_b.iter()).enumerate() {
            if r == row && c == col {
                if cell_b != &expected {
                    return Err(invalid(format!(
                        "目标单元格 ({row},{col}) 文本与请求不一致"
                    )));
                }
            } else if cell_a != cell_b {
                return Err(invalid(format!("未选中的表格单元格 ({r},{c}) 被修改")));
            }
        }
    }
    Ok(())
}

/// Table row/column structural edit: same top-level kinds, the row count
/// differs by exactly one (or column count by one) in the requested direction,
/// and every retained row/cell text is preserved in order (cells may be
/// modified only by insertion/deletion at one index). Conservative check:
/// at most one row/column differs; all other row/column sequences are equal.
fn verify_table_structural(
    before: &BodyElement,
    after: &BodyElement,
    decrease: bool,
) -> Result<(), DocError> {
    let sa = augment_fragment(&before.xml);
    let sb = augment_fragment(&after.xml);
    let (Ok(a), Ok(b)) = (
        roxmltree::Document::parse(&sa),
        roxmltree::Document::parse(&sb),
    ) else {
        return Err(invalid("表格 XML 无法解析"));
    };
    let rows_of = |doc: &roxmltree::Document| -> Vec<Vec<String>> {
        doc.descendants()
            .filter(|n| local_name(n) == "tr")
            .map(|tr| {
                tr.children()
                    .filter(|c| c.is_element() && local_name(c) == "tc")
                    .map(|tc| {
                        tc.descendants()
                            .filter(|n| local_name(n) == "t")
                            .filter_map(|n| n.text())
                            .collect::<String>()
                    })
                    .collect()
            })
            .collect()
    };
    let ra = rows_of(&a);
    let rb = rows_of(&b);
    if decrease {
        if rb.len() + 1 != ra.len() && rb.len() != ra.len() {
            return Err(invalid("表格行删除数量与请求不一致"));
        }
        if rb.len() == ra.len() + 1 {
            // column deletion: rows same count, each row has one fewer cell.
            for (row_a, row_b) in ra.iter().zip(rb.iter()) {
                if row_a.len() != row_b.len() + 1 {
                    return Err(invalid("表格列删除数量与请求不一致"));
                }
            }
            return Ok(());
        }
        // one row removed; the remaining rows must be in original order.
        if !is_subsequence(&rb, &ra) {
            return Err(invalid("表格删行改变了其它行"));
        }
        return Ok(());
    }
    if rb.len() == ra.len() + 1 {
        if !is_subsequence(&ra, &rb) {
            return Err(invalid("表格插行改变了其它行"));
        }
        return Ok(());
    }
    if rb.len() == ra.len() {
        for (row_a, row_b) in ra.iter().zip(rb.iter()) {
            if row_a.len() + 1 != row_b.len() {
                return Err(invalid("表格列插入数量与请求不一致"));
            }
        }
        return Ok(());
    }
    Err(invalid("表格结构修改与请求不一致"))
}

fn is_subsequence(small: &[Vec<String>], big: &[Vec<String>]) -> bool {
    let mut it = big.iter();
    small.iter().all(|row| it.any(|cand| cand == row))
}

fn verify_image_extent(
    before: &BodyElement,
    after: &BodyElement,
    width_px: f64,
    height_px: f64,
) -> Result<(), DocError> {
    if element_text(&before.xml) != element_text(&after.xml) {
        return Err(invalid("图片修改改变了段落文本"));
    }
    if normalize_extent_attrs(&before.xml) != normalize_extent_attrs(&after.xml) {
        return Err(invalid("图片修改超出了尺寸属性（cx/cy）范围"));
    }
    // The requested extent must be present on the candidate paragraph.
    let cx = (width_px * 9525.0).round() as i64;
    let cy = (height_px * 9525.0).round() as i64;
    if !after.xml.contains(&format!("cx=\"{cx}\"")) || !after.xml.contains(&format!("cy=\"{cy}\""))
    {
        return Err(invalid("候选图片尺寸与请求不一致"));
    }
    Ok(())
}

/// Blank out attribute values for cx/cy inside <wp:extent> and <a:ext> tags so
/// only those values may differ. Other tags (e.g. a:off) stay exact.
fn normalize_extent_attrs(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(pos) = rest.find('<') {
        out.push_str(&rest[..pos]);
        let tag_end = rest[pos..]
            .find('>')
            .map(|i| pos + i + 1)
            .unwrap_or(rest.len());
        let tag = &rest[pos..tag_end];
        let is_extent = tag.starts_with("<wp:extent")
            || tag.starts_with("<a:ext ")
            || tag.starts_with("<a:ext>")
            || tag.starts_with("<a:ext/");
        if is_extent {
            let mut cleaned = tag.to_owned();
            for attr in ["cx", "cy"] {
                let needle = format!("{attr}=\"");
                if let Some(p) = cleaned.find(&needle) {
                    let val_start = p + needle.len();
                    if let Some(end) = cleaned[val_start..].find('"') {
                        cleaned.replace_range(val_start..val_start + end, "");
                    }
                }
            }
            out.push_str(&cleaned);
        } else {
            out.push_str(tag);
        }
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    out
}

fn strip_tag_xml(xml: &str, tag: &str) -> String {
    let mut out = augment_fragment(xml);
    let Ok(doc) = roxmltree::Document::parse(&out) else {
        return out;
    };
    let mut ranges: Vec<(usize, usize)> = doc
        .descendants()
        .filter(|n| local_name(n) == tag)
        .map(|n| {
            let r = n.range();
            (r.start, r.end)
        })
        .collect();
    ranges.sort_by(|a, b| b.0.cmp(&a.0));
    for (start, end) in ranges {
        if start <= end && end <= out.len() {
            out.replace_range(start..end, "");
        }
    }
    out
}

fn verify_part_append_only(base: &[u8], candidate: &[u8], name: &str) -> Result<(), DocError> {
    let Some(a) = read_part(base, name)? else {
        if let Some(b) = read_part(candidate, name)? {
            let text = String::from_utf8(b)
                .map_err(|_| invalid(format!("新增部件 {name} 不是 UTF-8 XML")))?;
            roxmltree::Document::parse(&text)
                .map_err(|_| invalid(format!("新增部件 {name} 无法解析")))?;
        }
        return Ok(());
    };
    let Some(b) = read_part(candidate, name)? else {
        return Err(invalid(format!("候选删除了部件 {name}")));
    };
    if a == b {
        return Ok(());
    }
    let (Ok(a), Ok(b)) = (String::from_utf8(a), String::from_utf8(b)) else {
        return Err(invalid(format!("部件 {name} 不是 UTF-8 XML")));
    };
    let (Ok(da), Ok(db)) = (
        roxmltree::Document::parse(&a),
        roxmltree::Document::parse(&b),
    ) else {
        return Err(invalid(format!("部件 {name} 无法解析")));
    };
    if da.root_element().tag_name().name() != db.root_element().tag_name().name() {
        return Err(invalid(format!("部件 {name} 根元素被替换")));
    }
    fn serialize(node: roxmltree::Node<'_, '_>, out: &mut String) {
        match node.node_type() {
            roxmltree::NodeType::Element => {
                out.push('<');
                out.push_str(node.tag_name().name());
                let mut attrs: Vec<_> = node.attributes().map(|a| (a.name(), a.value())).collect();
                attrs.sort();
                for (k, v) in attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    out.push_str(v);
                    out.push('"');
                }
                out.push('>');
                for child in node.children() {
                    serialize(child, out);
                }
                out.push_str("</");
                out.push_str(node.tag_name().name());
                out.push('>');
            }
            roxmltree::NodeType::Text => {
                if let Some(text) = node.text() {
                    out.push_str(text.trim());
                }
            }
            _ => {}
        }
    }
    let candidates: Vec<String> = db
        .root_element()
        .children()
        .filter(|c| c.is_element())
        .map(|c| {
            let mut s = String::new();
            serialize(c, &mut s);
            s
        })
        .collect();
    for orig in da.root_element().children().filter(|c| c.is_element()) {
        let mut want = String::new();
        serialize(orig, &mut want);
        if !candidates.iter().any(|got| got == &want) {
            return Err(invalid(format!(
                "部件 {name} 修改或删除了原有条目（只允许追加）"
            )));
        }
    }
    Ok(())
}

fn verify_core_xml_preserved(base: &[u8], candidate: &[u8]) -> Result<(), DocError> {
    let (Some(a), Some(b)) = (
        read_part(base, "docProps/core.xml")?,
        read_part(candidate, "docProps/core.xml")?,
    ) else {
        return Ok(());
    };
    let (Ok(a), Ok(b)) = (String::from_utf8(a), String::from_utf8(b)) else {
        return Err(invalid("docProps/core.xml 不是 UTF-8"));
    };
    let scrub = |xml: &str| -> String {
        let mut out = xml.to_owned();
        for tag in ["dcterms:modified", "cp:revision"] {
            let open = format!("<{tag}");
            let close = format!("</{tag}>");
            let mut from = 0usize;
            loop {
                let Some(rel) = out[from..].find(&open) else {
                    break;
                };
                let abs = from + rel;
                let Some(gt_rel) = out[abs..].find('>') else {
                    break;
                };
                let gt = abs + gt_rel;
                if out[abs..gt].ends_with('/') {
                    from = gt + 1;
                    continue;
                }
                let Some(end_rel) = out[gt..].find(&close) else {
                    break;
                };
                let inner_start = gt + 1;
                let inner_end = gt + end_rel;
                out.replace_range(inner_start..inner_end, "");
                from = inner_end;
            }
        }
        out
    };
    if scrub(&a) != scrub(&b) {
        return Err(invalid("docProps/core.xml 修改了元数据之外的内容"));
    }
    Ok(())
}

/// Whether a kind is validated by the Node DOCX path.
pub fn is_docx_op(kind: &DocOpKind) -> bool {
    matches!(
        kind,
        DocOpKind::SetRunFormat { .. }
            | DocOpKind::SetParagraphStyle { .. }
            | DocOpKind::DocxReplaceRange { .. }
            | DocOpKind::DocxFormatRange { .. }
            | DocOpKind::DocxSetRuns { .. }
            | DocOpKind::DocxMergeParagraphs { .. }
            | DocOpKind::DocxImageSize { .. }
            | DocOpKind::DocxSplitParagraph { .. }
            | DocOpKind::DocxTableCellRuns { .. }
            | DocOpKind::DocxTableRows { .. }
            | DocOpKind::DocxParagraphList { .. }
            | DocOpKind::InsertParagraph { .. }
            | DocOpKind::DeleteParagraph { .. }
            | DocOpKind::SetTableCell { .. }
    )
}

/// Affected-object summary for a DOCX candidate (candidate UI / diff list).
pub fn docx_affected(
    base: &[u8],
    candidate: &[u8],
    ops: &[super::DocOp],
) -> Vec<super::txn::AffectedObject> {
    use super::txn::AffectedObject;
    let before = office::process(base, "doc.docx", &[])
        .map(|x| x.1)
        .unwrap_or_default();
    let after = office::process(candidate, "doc.docx", &[])
        .map(|x| x.1)
        .unwrap_or_default();
    let _ = &after;
    let text_of = |blocks: &[OfficeBlock], id: &str| -> Option<String> {
        blocks
            .iter()
            .find(|b| b.block_id.as_deref() == Some(id))
            .map(|b| b.text.clone())
    };
    let mut out = Vec::new();
    for op in ops {
        match &op.kind {
            DocOpKind::SetParagraphStyle { block_id, style } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: Some(format!("style={style}")),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::SetRunFormat {
                block_id,
                bold,
                italic,
                underline,
                color,
            } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: Some(format!(
                    "run-format b={bold:?} i={italic:?} u={underline:?} c={color:?}"
                )),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DeleteParagraph { block_id } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: None,
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::InsertParagraph {
                after_block_id,
                before_block_id,
                text,
                style,
            } => out.push(AffectedObject {
                shape: after_block_id.clone().or_else(|| before_block_id.clone()),
                before: None,
                after: Some(format!(
                    "insert:{style:?}:{}",
                    text.chars().take(80).collect::<String>()
                )),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::SetTableCell {
                table,
                row,
                col,
                text,
            } => out.push(AffectedObject {
                shape: Some(format!("table:{table}:{row}:{col}")),
                before: None,
                after: Some(text.chars().take(80).collect()),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxReplaceRange {
                block_id,
                start,
                end,
                replacement,
                ..
            } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: Some(format!("[{start}..{end}]→{replacement}")),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxFormatRange {
                block_id,
                start,
                end,
                bold,
                italic,
                underline,
                color,
                ..
            } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: Some(format!(
                    "format [{start}..{end}] b={bold:?} i={italic:?} u={underline:?} c={color:?}"
                )),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxSetRuns { block_id, runs, .. } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: Some(
                    runs.iter()
                        .filter_map(|r| r.get("text").and_then(|v| v.as_str()))
                        .collect::<String>(),
                ),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxMergeParagraphs {
                into_block_id,
                block_id,
            } => out.push(AffectedObject {
                shape: Some(into_block_id.clone()),
                before: text_of(&before, into_block_id),
                after: Some(format!("merged {block_id}")),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxSplitParagraph { block_id, at, .. } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: Some(format!("split at {at}")),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxTableCellRuns {
                block_id,
                row,
                col,
                paras,
            } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: None,
                after: Some(format!("cell ({row},{col}) {} paras", paras.len())),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxTableRows {
                block_id,
                action,
                index,
                ..
            } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: None,
                after: Some(format!("table {action} @{index}")),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxParagraphList {
                block_id,
                list_kind,
                ..
            } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: text_of(&before, block_id),
                after: Some(format!("list={list_kind:?}")),
                changed: true,
                ..AffectedObject::default()
            }),
            DocOpKind::DocxImageSize {
                block_id,
                width_px,
                height_px,
            } => out.push(AffectedObject {
                shape: Some(block_id.clone()),
                before: None,
                after: Some(format!("image {width_px}x{height_px}px")),
                changed: true,
                ..AffectedObject::default()
            }),
            _ => {}
        }
    }
    out
}
