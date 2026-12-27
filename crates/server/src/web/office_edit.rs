use super::*;

#[derive(serde::Serialize)]
pub(super) struct Block {
    id: usize,
    label: String,
    text: String,
    editable: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    table: bool,
}
#[derive(Deserialize)]
pub(super) struct Edit {
    id: usize,
    text: String,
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
        .filter(|n| n.has_tag_name("t"))
        .filter_map(|n| n.text())
        .collect()
}

// Discover and patch in the same traversal so block IDs always refer to the displayed XML.
pub(super) fn process(bytes: &[u8], path: &str, edits: &[Edit]) -> Result<(Vec<u8>, Vec<Block>)> {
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
    let mut budget = 16 * 1024 * 1024;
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
                .filter(|n| n.has_tag_name("si"))
                .map(strings),
        );
    }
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
        let mut ops = Vec::new();
        let sheet = ext == "xlsx";
        let protected = sheet && doc.descendants().any(|n| n.has_tag_name("sheetProtection"));
        for node in doc
            .descendants()
            .filter(|n| n.has_tag_name(if sheet { "c" } else { "p" }))
        {
            let id = blocks.len();
            let table = node.ancestors().any(|n| n.has_tag_name("tc"));
            let mut runs = Vec::new();
            let (label, text, editable) = if sheet {
                let cell = node.attribute("r").unwrap_or("?");
                let ty = node.attribute("t").unwrap_or("n");
                let value = node
                    .children()
                    .find(|n| n.has_tag_name("v"))
                    .and_then(|n| n.text())
                    .unwrap_or("");
                let formula = node.children().find(|n| n.has_tag_name("f"));
                let text = if let Some(f) = formula {
                    format!("={}", f.text().unwrap_or(""))
                } else {
                    match ty {
                        "s" => shared
                            .get(value.parse::<usize>()?)
                            .context("无效的共享字符串")?
                            .clone(),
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
                        .all(|n| n.has_tag_name("v") || n.has_tag_name("is"));
                (format!("工作表 {num} · {cell}"), text, safe)
            } else {
                if node.ancestors().skip(1).any(|n| n.has_tag_name("p")) {
                    continue;
                }
                let safe = node.children().filter(|n| n.is_element()).all(|n| {
                    n.has_tag_name("pPr")
                        || n.has_tag_name("endParaRPr")
                        || (n.has_tag_name("r")
                            && n.children()
                                .filter(|c| c.is_element())
                                .all(|c| c.has_tag_name("rPr") || c.has_tag_name("t")))
                });
                runs.extend(node.descendants().filter(|n| n.has_tag_name("t")));
                if runs.is_empty() {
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
            blocks.push(Block {
                id,
                label,
                text,
                editable,
                table,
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
        if let Some(xml) = changed.get(f.name()) {
            dst.start_file(f.name(), zip::write::SimpleFileOptions::default())?;
            dst.write_all(xml.as_bytes())?;
        } else {
            dst.raw_copy_file(f)?;
        }
    }
    Ok((dst.finish()?.into_inner(), blocks))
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
