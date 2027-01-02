use super::*;
use office_ops::apply_op;
use std::io::{Cursor, Read, Write};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn package(parts: &[(&str, &str)]) -> Vec<u8> {
    package_methods(
        &parts
            .iter()
            .map(|(name, body)| (*name, *body, CompressionMethod::Deflated))
            .collect::<Vec<_>>(),
    )
}

fn package_methods(parts: &[(&str, &str, CompressionMethod)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body, method) in parts {
        writer
            .start_file(
                *name,
                SimpleFileOptions::default().compression_method(*method),
            )
            .unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn unzip_part(bytes: &[u8], name: &str) -> String {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut body = String::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_string(&mut body)
        .unwrap();
    body
}

fn entry_compression(bytes: &[u8], name: &str) -> CompressionMethod {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    archive.by_name(name).unwrap().compression()
}

fn entry_bytes(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut body = Vec::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_end(&mut body)
        .unwrap();
    body
}

fn blocks_of(bytes: &[u8], path: &str) -> Vec<OfficeBlock> {
    office::process(bytes, path, &[]).unwrap().1
}

fn apply(bytes: &[u8], format: DocumentFormat, kind: DocOpKind) -> Vec<u8> {
    apply_op(bytes, format, &kind).unwrap()
}

fn apply_err(bytes: &[u8], format: DocumentFormat, kind: DocOpKind) -> DocError {
    apply_op(bytes, format, &kind).unwrap_err()
}

fn xlsx_fixture(sheet_xml: &str, extra_sheet: Option<&str>) -> Vec<u8> {
    let workbook_xml = r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Protected" sheetId="2" r:id="rId2"/></sheets><calcPr calcId="123" fullCalcOnLoad="0"/></workbook>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#;
    let mut parts: Vec<(&str, &str)> = vec![
        ("xl/workbook.xml", workbook_xml),
        ("xl/_rels/workbook.xml.rels", rels_xml),
        ("xl/worksheets/sheet1.xml", sheet_xml),
        (
            "xl/worksheets/sheet2.xml",
            extra_sheet.unwrap_or(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetProtection sheet="1" objects="1" scenarios="1"/><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#,
            ),
        ),
        ("xl/styles.xml", "<style>preserve-me</style>"),
        ("[Content_Types].xml", "<Types/>"),
    ];
    parts.sort_by_key(|(name, _)| *name);
    package(&parts)
}

#[test]
fn xlsx_set_cell_handles_types_inserts_rows_dimension_and_preserves_zip() {
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:C1"/><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>old</t></is></c><c r="C1"><v>42</v></c></row></sheetData></worksheet>"#;
    // Put sheet1 stored so we can assert changed-entry compression is preserved.
    let workbook_xml = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let rels_xml = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let original = package_methods(&[
        ("xl/workbook.xml", workbook_xml, CompressionMethod::Deflated),
        (
            "xl/_rels/workbook.xml.rels",
            rels_xml,
            CompressionMethod::Deflated,
        ),
        ("xl/worksheets/sheet1.xml", sheet, CompressionMethod::Stored),
        (
            "[Content_Types].xml",
            "<Types/>",
            CompressionMethod::Deflated,
        ),
    ]);
    let styles_before = entry_bytes(&original, "[Content_Types].xml");

    // String with XML special characters -> inlineStr, sharedStrings untouched.
    let out = apply(
        &original,
        DocumentFormat::Xlsx,
        DocOpKind::SetCell {
            sheet: SheetRef::Name("Data".into()),
            cell: "A1".into(),
            value: CellValue::String("Tom & <Jerry>".into()),
        },
    );
    let xml = unzip_part(&out, "xl/worksheets/sheet1.xml");
    assert!(xml.contains("t=\"inlineStr\""), "{xml}");
    assert!(
        xml.contains("<is><t xml:space=\"preserve\">Tom &amp; &lt;Jerry&gt;</t></is>"),
        "{xml}"
    );
    assert!(!xml.contains("sharedStrings"));
    assert_eq!(blocks_of(&out, "a.xlsx")[0].text, "Tom & <Jerry>");
    assert_eq!(blocks_of(&out, "a.xlsx")[0].sheet.as_deref(), Some("Data"));
    assert_eq!(blocks_of(&out, "a.xlsx")[0].cell.as_deref(), Some("A1"));
    assert_eq!(entry_bytes(&out, "[Content_Types].xml"), styles_before);
    assert_eq!(
        entry_compression(&out, "xl/worksheets/sheet1.xml"),
        CompressionMethod::Stored
    );
    super::zip_guard::validate_zip(&out).unwrap();

    // Numeric and boolean writes.
    let out = apply(
        &out,
        DocumentFormat::Xlsx,
        DocOpKind::SetCell {
            sheet: SheetRef::Index(1),
            cell: "B1".into(),
            value: CellValue::Number(serde_json::Number::from_f64(3.5).unwrap()),
        },
    );
    let xml = unzip_part(&out, "xl/worksheets/sheet1.xml");
    assert!(xml.contains("<c r=\"B1\"><v>3.5</v></c>"), "{xml}");
    // Insertion keeps cell order A1, B1, C1.
    let pos_a = xml.find("r=\"A1\"").unwrap();
    let pos_b = xml.find("r=\"B1\"").unwrap();
    let pos_c = xml.find("r=\"C1\"").unwrap();
    assert!(pos_a < pos_b && pos_b < pos_c, "{xml}");

    let out = apply(
        &out,
        DocumentFormat::Xlsx,
        DocOpKind::SetCell {
            sheet: SheetRef::Index(1),
            cell: "D5".into(),
            value: CellValue::Bool(true),
        },
    );
    let xml = unzip_part(&out, "xl/worksheets/sheet1.xml");
    assert!(xml.contains("r=\"D5\" t=\"b\"><v>1</v>"), "{xml}");
    // New row is appended after row 1 and dimension expanded to D5.
    assert!(
        xml.find("r=\"1\"").unwrap() < xml.find("r=\"5\"").unwrap(),
        "{xml}"
    );
    assert!(xml.contains("ref=\"A1:D5\""), "{xml}");
    assert!(roxmltree::Document::parse(&xml).is_ok());
    assert_eq!(blocks_of(&out, "a.xlsx").last().unwrap().text, "true");

    // New row inserted in sorted position when a later row already exists.
    let ordered = apply(
        &out,
        DocumentFormat::Xlsx,
        DocOpKind::SetCell {
            sheet: SheetRef::Index(1),
            cell: "A3".into(),
            value: CellValue::String("mid".into()),
        },
    );
    let xml = unzip_part(&ordered, "xl/worksheets/sheet1.xml");
    let r3 = xml.find("r=\"3\"").unwrap();
    let r5 = xml.find("r=\"5\"").unwrap();
    assert!(r3 < r5, "{xml}");
}

#[test]
fn xlsx_set_cell_rejects_protected_sheet_and_invalid_addresses() {
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#;
    let bytes = xlsx_fixture(sheet, None);
    let protected = apply_err(
        &bytes,
        DocumentFormat::Xlsx,
        DocOpKind::SetCell {
            sheet: SheetRef::Name("Protected".into()),
            cell: "A1".into(),
            value: CellValue::Number(serde_json::Number::from(2)),
        },
    );
    assert_eq!(protected.code(), "read_only");
    let protected_formula = apply_err(
        &bytes,
        DocumentFormat::Xlsx,
        DocOpKind::SetFormula {
            sheet: SheetRef::Index(2),
            cell: "A1".into(),
            formula: "1+1".into(),
        },
    );
    assert_eq!(protected_formula.code(), "read_only");
    for bad in ["A0", "XFE1", "1A", "A", "A1048577", "A1:B2"] {
        let error = apply_err(
            &bytes,
            DocumentFormat::Xlsx,
            DocOpKind::SetCell {
                sheet: SheetRef::Index(1),
                cell: bad.into(),
                value: CellValue::String("x".into()),
            },
        );
        assert_eq!(error.code(), "invalid_input", "{bad}");
    }
    let missing_sheet = apply_err(
        &bytes,
        DocumentFormat::Xlsx,
        DocOpKind::SetCell {
            sheet: SheetRef::Name("Nope".into()),
            cell: "A1".into(),
            value: CellValue::String("x".into()),
        },
    );
    assert_eq!(missing_sheet.code(), "invalid_input");
    // Format mismatch.
    let wrong = apply_err(
        &bytes,
        DocumentFormat::Docx,
        DocOpKind::SetCell {
            sheet: SheetRef::Index(1),
            cell: "A1".into(),
            value: CellValue::String("x".into()),
        },
    );
    assert_eq!(wrong.code(), "invalid_input");
}

#[test]
fn xlsx_set_formula_clears_cache_sets_calcpr_and_rejects_bad_input() {
    let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:B1"/><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1" s="2" t="str"><f>1+1</f><v>2</v></c></row></sheetData></worksheet>"#;
    let bytes = xlsx_fixture(sheet, None);
    let out = apply(
        &bytes,
        DocumentFormat::Xlsx,
        DocOpKind::SetFormula {
            sheet: SheetRef::Name("Data".into()),
            cell: "B1".into(),
            formula: "=SUM(A1,C1)".into(),
        },
    );
    let xml = unzip_part(&out, "xl/worksheets/sheet1.xml");
    assert!(
        xml.contains("<c r=\"B1\" s=\"2\"><f>SUM(A1,C1)</f></c>"),
        "{xml}"
    );
    assert!(
        !xml.contains("<v>2</v>"),
        "stale cache must be cleared: {xml}"
    );
    assert!(!xml.contains(" t=\"str\""), "{xml}");
    let workbook = unzip_part(&out, "xl/workbook.xml");
    assert!(workbook.contains("fullCalcOnLoad=\"1\""), "{workbook}");
    assert!(!workbook.contains("fullCalcOnLoad=\"0\""), "{workbook}");
    let blocks = blocks_of(&out, "a.xlsx");
    assert_eq!(blocks[1].text, "=SUM(A1,C1)");
    assert_eq!(blocks[1].formula.as_deref(), Some("SUM(A1,C1)"));

    // calcPr created when absent (before extLst).
    let workbook_plain = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets><extLst><ext/></extLst></workbook>"#;
    let rels_xml = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let no_calc = package(&[
        ("xl/workbook.xml", workbook_plain),
        ("xl/_rels/workbook.xml.rels", rels_xml),
        (
            "xl/worksheets/sheet1.xml",
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let out = apply(
        &no_calc,
        DocumentFormat::Xlsx,
        DocOpKind::SetFormula {
            sheet: SheetRef::Index(1),
            cell: "B1".into(),
            formula: "A1*2".into(),
        },
    );
    let workbook = unzip_part(&out, "xl/workbook.xml");
    assert!(
        workbook.contains("<calcPr fullCalcOnLoad=\"1\"/>"),
        "{workbook}"
    );
    assert!(
        workbook.find("calcPr").unwrap() < workbook.find("extLst").unwrap(),
        "{workbook}"
    );

    // Shared formula target is rejected instead of corrupting dependents.
    let shared_sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f t="shared" si="0" ref="A1:A2">1+1</f><v>2</v></c><c r="A2"><f t="shared" si="0"/><v>2</v></c></row></sheetData></worksheet>"#;
    let shared = xlsx_fixture(shared_sheet, None);
    let rejected = apply_err(
        &shared,
        DocumentFormat::Xlsx,
        DocOpKind::SetFormula {
            sheet: SheetRef::Index(1),
            cell: "A1".into(),
            formula: "2+2".into(),
        },
    );
    assert_eq!(rejected.code(), "unsupported");

    for bad in ["", "=", "=1+", "1+1\n", "SUM(", "\"unterminated"] {
        let error = apply_err(
            &bytes,
            DocumentFormat::Xlsx,
            DocOpKind::SetFormula {
                sheet: SheetRef::Index(1),
                cell: "A1".into(),
                formula: bad.into(),
            },
        );
        assert_eq!(error.code(), "invalid_input", "formula {bad:?}");
    }
    let too_long = format!("={}", "1+".repeat(5000));
    let error = apply_err(
        &bytes,
        DocumentFormat::Xlsx,
        DocOpKind::SetFormula {
            sheet: SheetRef::Index(1),
            cell: "A1".into(),
            formula: too_long,
        },
    );
    assert_eq!(error.code(), "invalid_input");
}

fn docx_fixture() -> Vec<u8> {
    let document = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body><w:p w14:paraId="11111111"><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Arial"/><w:color w:val="00FF00"/><w:u w:val="double"/></w:rPr><w:t>Alpha</w:t></w:r></w:p><w:p><w:r><w:t>Beta &amp; &lt;x&gt;</w:t></w:r></w:p><w:p><w:r><w:t>Alpha</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr></w:body></w:document>"#;
    package_methods(&[
        ("word/document.xml", document, CompressionMethod::Stored),
        (
            "word/styles.xml",
            "<styles>preserve-me</styles>",
            CompressionMethod::Deflated,
        ),
        (
            "[Content_Types].xml",
            "<Types/>",
            CompressionMethod::Deflated,
        ),
    ])
}

#[test]
fn docx_insert_delete_style_run_format_table_and_sectpr() {
    let original = docx_fixture();
    let styles_before = entry_bytes(&original, "word/styles.xml");
    let blocks = blocks_of(&original, "a.docx");
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[0].block_id.as_deref(), Some("p-11111111"));
    assert_eq!(blocks[0].style.as_deref(), Some("Title"));
    assert!(blocks[3].table_ref.is_some());
    let beta_id = blocks[1].block_id.clone().unwrap();
    let alpha_id = blocks[2].block_id.clone().unwrap();
    assert!(beta_id.starts_with("p-") && alpha_id.starts_with("p-"));
    assert_ne!(beta_id, alpha_id);
    assert_ne!(alpha_id, "p-11111111");

    // insert_paragraph after p1 with style, escaping and newline -> w:br.
    let out = apply(
        &original,
        DocumentFormat::Docx,
        DocOpKind::InsertParagraph {
            after_block_id: Some("p-11111111".into()),
            before_block_id: None,
            text: "Hello & <World>\nline2".into(),
            style: Some("Heading1".into()),
        },
    );
    let xml = unzip_part(&out, "word/document.xml");
    assert!(xml.contains("w:val=\"Heading1\""), "{xml}");
    assert!(xml.contains("Hello &amp; &lt;World&gt;"), "{xml}");
    assert!(xml.contains("<w:br/>"), "{xml}");
    assert!(
        xml.rfind("sectPr").unwrap() > xml.find("Heading1").unwrap(),
        "{xml}"
    );
    let after_insert = blocks_of(&out, "a.docx");
    assert_eq!(after_insert.len(), 5);
    assert_eq!(after_insert[1].text, "Hello & <World>line2");
    assert_eq!(after_insert[1].style.as_deref(), Some("Heading1"));
    assert_eq!(entry_bytes(&out, "word/styles.xml"), styles_before);
    assert_eq!(
        entry_compression(&out, "word/document.xml"),
        CompressionMethod::Stored
    );
    super::zip_guard::validate_zip(&out).unwrap();

    // insert before the Beta paragraph using its stable content id, style Normal => no pPr.
    let beta_id = after_insert[2].block_id.clone().unwrap();
    let out = apply(
        &out,
        DocumentFormat::Docx,
        DocOpKind::InsertParagraph {
            after_block_id: None,
            before_block_id: Some(beta_id.clone()),
            text: "Before beta".into(),
            style: Some("Normal".into()),
        },
    );
    let after_before = blocks_of(&out, "a.docx");
    assert_eq!(after_before[2].text, "Before beta");
    assert_eq!(after_before[3].text, "Beta & <x>");
    assert_eq!(after_before[2].style, None);

    // set_paragraph_style updates existing pStyle.
    let out = apply(
        &out,
        DocumentFormat::Docx,
        DocOpKind::SetParagraphStyle {
            block_id: beta_id.clone(),
            style: "Heading2".into(),
        },
    );
    assert_eq!(
        blocks_of(&out, "a.docx")[3].style.as_deref(),
        Some("Heading2")
    );

    // set_run_format keeps schema order rFonts, b, i, color and removes u when false.
    let out = apply(
        &out,
        DocumentFormat::Docx,
        DocOpKind::SetRunFormat {
            block_id: "p-11111111".into(),
            bold: Some(true),
            italic: Some(true),
            underline: Some(Underline::Flag(false)),
            color: Some("FF0000".into()),
        },
    );
    let xml = unzip_part(&out, "word/document.xml");
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let rpr = doc
        .descendants()
        .find(|node| node.attribute("paraId") == Some("11111111"))
        .unwrap()
        .descendants()
        .find(|node| node.tag_name().name() == "rPr")
        .unwrap();
    let names: Vec<&str> = rpr
        .children()
        .filter(|child| child.is_element())
        .map(|child| child.tag_name().name())
        .collect();
    assert_eq!(names, vec!["rFonts", "b", "i", "color"], "{xml}");
    let color = rpr
        .children()
        .find(|child| child.tag_name().name() == "color")
        .unwrap();
    assert_eq!(color.attribute("val"), Some("FF0000"));

    // set_table_cell preserves pPr and rPr, replaces text with escaped newline.
    let out = apply(
        &out,
        DocumentFormat::Docx,
        DocOpKind::SetTableCell {
            table: 0,
            row: 0,
            col: 0,
            text: "new & cell\nsecond".into(),
        },
    );
    let xml = unzip_part(&out, "word/document.xml");
    assert!(xml.contains("w:val=\"center\""), "{xml}");
    assert!(xml.contains("<w:br/>"), "{xml}");
    let table_block = blocks_of(&out, "a.docx")
        .into_iter()
        .find(|block| block.table)
        .unwrap();
    assert_eq!(table_block.text, "new & cellsecond");

    // Out of range table/cell errors.
    let error = apply_err(
        &out,
        DocumentFormat::Docx,
        DocOpKind::SetTableCell {
            table: 2,
            row: 0,
            col: 0,
            text: "x".into(),
        },
    );
    assert_eq!(error.code(), "invalid_input");

    // delete_paragraph with stable id; sectPr survives.
    let out = apply(
        &out,
        DocumentFormat::Docx,
        DocOpKind::DeleteParagraph { block_id: beta_id },
    );
    let xml = unzip_part(&out, "word/document.xml");
    assert!(xml.contains("sectPr"));
    assert!(!xml.contains("Beta &amp; &lt;x&gt;"));
    // Missing block id -> structured error.
    let error = apply_err(
        &out,
        DocumentFormat::Docx,
        DocOpKind::DeleteParagraph {
            block_id: "p-does-not-exist".into(),
        },
    );
    assert_eq!(error.code(), "invalid_input");
    assert!(error.message().contains("段落不存在"));
}

#[test]
fn docx_delete_protects_sectpr_table_last_and_only_paragraph() {
    let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>only</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
    let single = package(&[("word/document.xml", document)]);
    let error = apply_err(
        &single,
        DocumentFormat::Docx,
        DocOpKind::DeleteParagraph {
            block_id: "0".into(),
        },
    );
    assert_eq!(error.code(), "invalid_input");

    let table_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl><w:tr><w:tc><w:p><w:r><w:t>only cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>tail</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
    let table_bytes = package(&[("word/document.xml", table_doc)]);
    let table_block = blocks_of(&table_bytes, "a.docx")
        .into_iter()
        .find(|block| block.table)
        .unwrap();
    let error = apply_err(
        &table_bytes,
        DocumentFormat::Docx,
        DocOpKind::DeleteParagraph {
            block_id: table_block.block_id.unwrap(),
        },
    );
    assert_eq!(error.code(), "invalid_input");

    let sect_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:sectPr/></w:pPr><w:r><w:t>section</w:t></w:r></w:p><w:p><w:r><w:t>keep</w:t></w:r></w:p></w:body></w:document>"#;
    let sect_bytes = package(&[("word/document.xml", sect_doc)]);
    let first = blocks_of(&sect_bytes, "a.docx")[0]
        .block_id
        .clone()
        .unwrap();
    let error = apply_err(
        &sect_bytes,
        DocumentFormat::Docx,
        DocOpKind::DeleteParagraph { block_id: first },
    );
    assert_eq!(error.code(), "invalid_input");
    assert!(error.message().contains("sectPr"));
}

fn pptx_fixture() -> Vec<u8> {
    let slide = r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr wrap="square"/><a:lstStyle/><a:p><a:pPr algn="ctr"/><a:r><a:rPr lang="en-US" sz="2400"/><a:t>Old title</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Body 2"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>Body</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="4" name="NoText 3"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/></p:sp></p:spTree></p:cSld></p:sld>"#;
    let slide2 = r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="S2"/></p:nvSpPr><p:txBody><a:bodyPr/><a:p><a:r><a:t>Slide two</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
    package(&[
        ("ppt/slides/slide1.xml", slide),
        ("ppt/slides/slide2.xml", slide2),
    ])
}

#[test]
fn pptx_set_shape_text_handles_paragraphs_formatting_and_errors() {
    let original = pptx_fixture();
    let slide2_before = entry_bytes(&original, "ppt/slides/slide2.xml");
    let blocks = blocks_of(&original, "a.pptx");
    let title_block = blocks
        .iter()
        .find(|block| block.text == "Old title")
        .unwrap();
    assert_eq!(title_block.slide, Some(1));
    assert_eq!(title_block.shape.as_deref(), Some("Title 1"));
    assert_eq!(title_block.shape_id, Some(2));

    let out = apply(
        &original,
        DocumentFormat::Pptx,
        DocOpKind::SetShapeText {
            slide: 1,
            shape: Some("Title 1".into()),
            creation_id: None,
            shape_id: None,
            text: "Hello & <PPT>\nSecond line\n\nLast".into(),
        },
    );
    let xml = unzip_part(&out, "ppt/slides/slide1.xml");
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let shape = doc
        .descendants()
        .find(|node| node.tag_name().name() == "sp")
        .unwrap();
    let tx = shape
        .children()
        .find(|child| child.tag_name().name() == "txBody")
        .unwrap();
    assert!(
        tx.children()
            .any(|child| child.tag_name().name() == "bodyPr")
    );
    assert!(
        tx.children()
            .any(|child| child.tag_name().name() == "lstStyle")
    );
    let paragraphs: Vec<_> = tx
        .children()
        .filter(|child| child.tag_name().name() == "p")
        .collect();
    assert_eq!(paragraphs.len(), 4);
    assert!(
        paragraphs
            .iter()
            .all(|paragraph| paragraph.tag_name().namespace()
                == Some("http://schemas.openxmlformats.org/drawingml/2006/main"))
    );
    // Formatting template preserved on first paragraph.
    assert!(paragraphs[0]
        .children()
        .any(|child| child.tag_name().name() == "pPr" && child.attribute("algn") == Some("ctr")));
    assert!(
        paragraphs[0]
            .descendants()
            .any(|node| node.tag_name().name() == "rPr" && node.attribute("sz") == Some("2400"))
    );
    let texts: Vec<String> = paragraphs
        .iter()
        .map(|paragraph| {
            paragraph
                .descendants()
                .filter(|node| node.tag_name().name() == "t")
                .filter_map(|node| node.text())
                .collect::<String>()
        })
        .collect();
    assert_eq!(texts, vec!["Hello & <PPT>", "Second line", "", "Last"]);
    // Other slide bytes untouched.
    assert_eq!(entry_bytes(&out, "ppt/slides/slide2.xml"), slide2_before);
    super::zip_guard::validate_zip(&out).unwrap();

    // Locate by shape_id.
    let by_id = apply(
        &out,
        DocumentFormat::Pptx,
        DocOpKind::SetShapeText {
            slide: 1,
            shape: None,
            creation_id: None,
            shape_id: Some(3),
            text: "New body".into(),
        },
    );
    let blocks = blocks_of(&by_id, "a.pptx");
    assert!(
        blocks
            .iter()
            .any(|block| block.text == "New body" && block.shape.as_deref() == Some("Body 2"))
    );

    // Missing shape / slide / no txBody.
    let missing_shape = apply_err(
        &out,
        DocumentFormat::Pptx,
        DocOpKind::SetShapeText {
            slide: 1,
            shape: Some("Missing".into()),
            creation_id: None,
            shape_id: None,
            text: "x".into(),
        },
    );
    assert_eq!(missing_shape.code(), "invalid_input");
    let missing_slide = apply_err(
        &out,
        DocumentFormat::Pptx,
        DocOpKind::SetShapeText {
            slide: 9,
            shape: Some("Title 1".into()),
            creation_id: None,
            shape_id: None,
            text: "x".into(),
        },
    );
    assert_eq!(missing_slide.code(), "invalid_input");
    let no_text = apply_err(
        &out,
        DocumentFormat::Pptx,
        DocOpKind::SetShapeText {
            slide: 1,
            shape: Some("NoText 3".into()),
            creation_id: None,
            shape_id: None,
            text: "x".into(),
        },
    );
    assert_eq!(no_text.code(), "unsupported");
}

#[test]
fn batch_with_invalid_semantic_op_is_atomic_and_leaves_disk_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let original = docx_fixture();
    std::fs::write(dir.path().join("doc.docx"), &original).unwrap();
    let files = std::sync::Arc::new(files::Files::open(dir.path()).unwrap());
    let store = DocumentStore::new(files);
    let opened = store.open("doc.docx", None).unwrap();
    let base = opened.view_revision.clone();
    let error = store
        .apply(
            &opened.doc_id,
            vec![
                DocOp {
                    op_id: "good".into(),
                    base_revision: base.clone(),
                    actor: Actor::default(),
                    timestamp: 0,
                    kind: DocOpKind::InsertParagraph {
                        after_block_id: Some("p-11111111".into()),
                        before_block_id: None,
                        text: "valid".into(),
                        style: None,
                    },
                },
                DocOp {
                    op_id: "bad".into(),
                    base_revision: String::new(),
                    actor: Actor::default(),
                    timestamp: 0,
                    kind: DocOpKind::DeleteParagraph {
                        block_id: "missing".into(),
                    },
                },
            ],
            None,
        )
        .unwrap_err();
    assert_eq!(error.code(), "invalid_input");
    let snapshot = store.snapshot(&opened.doc_id, None).unwrap();
    assert_eq!(snapshot.view_revision, base);
    assert!(!snapshot.dirty);
    assert!(snapshot.staged_ops.is_empty());
    assert_eq!(
        std::fs::read(dir.path().join("doc.docx")).unwrap(),
        original
    );
}

fn find_soffice() -> Option<std::path::PathBuf> {
    if let Ok(output) = std::process::Command::new("which").arg("soffice").output() {
        if output.status.success() {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(std::path::PathBuf::from(path));
            }
        }
    }
    let mac = std::path::PathBuf::from("/Applications/LibreOffice.app/Contents/MacOS/soffice");
    mac.is_file().then_some(mac)
}

fn soffice_convert(
    soffice: &std::path::Path,
    input: &std::path::Path,
    format: &str,
    outdir: &std::path::Path,
) -> Result<(), String> {
    let profile = tempfile::tempdir().map_err(|e| e.to_string())?;
    let uri = format!("file://{}", profile.path().display());
    let output = std::process::Command::new(soffice)
        .arg(format!("-env:UserInstallation={uri}"))
        .args(["--headless", "--convert-to", format, "--outdir"])
        .arg(outdir)
        .arg(input)
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "soffice failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

fn valid_xlsx_fixture() -> Vec<u8> {
    let types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets><calcPr calcId="1"/></workbook>"#;
    let workbook_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sheet = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:C1"/><sheetData><row r="1"><c r="A1"><v>10</v></c><c r="C1"><v>3</v></c></row></sheetData></worksheet>"#;
    package(&[
        ("[Content_Types].xml", types),
        ("_rels/.rels", root_rels),
        ("xl/workbook.xml", workbook),
        ("xl/_rels/workbook.xml.rels", workbook_rels),
        ("xl/worksheets/sheet1.xml", sheet),
    ])
}

fn valid_docx_fixture() -> Vec<u8> {
    let types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let document = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>old</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr></w:body></w:document>"#;
    package(&[
        ("[Content_Types].xml", types),
        ("_rels/.rels", root_rels),
        ("word/document.xml", document),
    ])
}

fn valid_pptx_fixture() -> Vec<u8> {
    let types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/></Types>"#;
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#;
    let presentation = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst><p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#;
    let presentation_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#;
    let master = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sldMaster xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/><p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst></p:sldMaster>"#;
    let master_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#;
    let layout = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sldLayout xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" type="blank" preserve="1"><p:cSld name="Blank"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#;
    let layout_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/></Relationships>"#;
    let slide = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>Old</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
    let slide_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#;
    package(&[
        ("[Content_Types].xml", types),
        ("_rels/.rels", root_rels),
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", presentation_rels),
        ("ppt/slideMasters/slideMaster1.xml", master),
        ("ppt/slideMasters/_rels/slideMaster1.xml.rels", master_rels),
        ("ppt/slideLayouts/slideLayout1.xml", layout),
        ("ppt/slideLayouts/_rels/slideLayout1.xml.rels", layout_rels),
        ("ppt/slides/slide1.xml", slide),
        ("ppt/slides/_rels/slide1.xml.rels", slide_rels),
    ])
}

#[test]
fn libreoffice_opens_and_recalculates_generated_documents() {
    let Some(soffice) = find_soffice() else {
        eprintln!("skipping LibreOffice verification: soffice not found");
        return;
    };
    let dir = tempfile::tempdir().unwrap();

    // XLSX: formula + explicit value recalculate to 13 in LibreOffice.
    let xlsx = apply(
        &valid_xlsx_fixture(),
        DocumentFormat::Xlsx,
        DocOpKind::SetFormula {
            sheet: SheetRef::Name("Data".into()),
            cell: "B1".into(),
            formula: "SUM(A1,C1)".into(),
        },
    );
    let xlsx_path = dir.path().join("book.xlsx");
    std::fs::write(&xlsx_path, &xlsx).unwrap();
    let xlsx_out = dir.path().join("xlsx-out");
    std::fs::create_dir(&xlsx_out).unwrap();
    soffice_convert(&soffice, &xlsx_path, "xlsx", &xlsx_out)
        .unwrap_or_else(|e| panic!("LibreOffice must open generated xlsx: {e}"));
    let converted = std::fs::read(xlsx_out.join("book.xlsx")).unwrap();
    let converted_sheet = unzip_part(&converted, "xl/worksheets/sheet1.xml");
    let doc = roxmltree::Document::parse(&converted_sheet).unwrap();
    let b1 = doc
        .descendants()
        .find(|node| node.tag_name().name() == "c" && node.attribute("r") == Some("B1"))
        .expect("B1 exists after recalc");
    let value = b1
        .children()
        .find(|child| child.tag_name().name() == "v")
        .and_then(|v| v.text())
        .unwrap_or("");
    assert_eq!(
        value, "13",
        "LibreOffice recalculated B1: {converted_sheet}"
    );

    // DOCX: insert paragraph + run format opens in LibreOffice.
    let opened_docx = valid_docx_fixture();
    let blocks = blocks_of(&opened_docx, "a.docx");
    let original_id = blocks[0].block_id.clone().unwrap();
    let docx = apply(
        &opened_docx,
        DocumentFormat::Docx,
        DocOpKind::InsertParagraph {
            after_block_id: Some(original_id.clone()),
            before_block_id: None,
            text: "Inserted para\nsecond line".into(),
            style: Some("Heading1".into()),
        },
    );
    let blocks = blocks_of(&docx, "a.docx");
    let docx = apply(
        &docx,
        DocumentFormat::Docx,
        DocOpKind::SetRunFormat {
            block_id: blocks[1].block_id.clone().unwrap(),
            bold: Some(true),
            italic: Some(true),
            underline: Some(Underline::Flag(true)),
            color: Some("FF0000".into()),
        },
    );
    let docx_path = dir.path().join("doc.docx");
    std::fs::write(&docx_path, &docx).unwrap();
    let docx_out = dir.path().join("docx-out");
    std::fs::create_dir(&docx_out).unwrap();
    soffice_convert(&soffice, &docx_path, "docx", &docx_out)
        .unwrap_or_else(|e| panic!("LibreOffice must open generated docx: {e}"));
    let converted_docx = std::fs::read(docx_out.join("doc.docx")).unwrap();
    roxmltree::Document::parse(&unzip_part(&converted_docx, "word/document.xml")).unwrap();

    // PPTX: set_shape_text keeps DrawingML namespaces valid for LibreOffice.
    let pptx = apply(
        &valid_pptx_fixture(),
        DocumentFormat::Pptx,
        DocOpKind::SetShapeText {
            slide: 1,
            shape: Some("Title 1".into()),
            creation_id: None,
            shape_id: None,
            text: "Hello\nSecond line".into(),
        },
    );
    let pptx_path = dir.path().join("deck.pptx");
    std::fs::write(&pptx_path, &pptx).unwrap();
    let pptx_out = dir.path().join("pptx-out");
    std::fs::create_dir(&pptx_out).unwrap();
    soffice_convert(&soffice, &pptx_path, "pptx", &pptx_out)
        .unwrap_or_else(|e| panic!("LibreOffice must open generated pptx: {e}"));
    let converted_pptx = std::fs::read(pptx_out.join("deck.pptx")).unwrap();
    roxmltree::Document::parse(&unzip_part(&converted_pptx, "ppt/slides/slide1.xml")).unwrap();
}

#[test]
fn pptx_bounds_roundtrip_preserves_text_and_protects_locked_objects() {
    let xml = unzip_part(&pptx_fixture(), "ppt/slides/slide1.xml").replacen(
        "<p:spPr/>",
        r#"<p:spPr><a:xfrm><a:off x="100" y="200"/><a:ext cx="300" cy="400"/></a:xfrm></p:spPr>"#,
        1,
    );
    let pack = |s: &str| package(&[("ppt/slides/slide1.xml", s)]);
    let op = DocOpKind::SetShapeBounds {
        slide: 1,
        shape_id: 2,
        x: 900,
        y: 800,
        cx: 700,
        cy: 600,
    };
    let saved = apply(&pack(&xml), DocumentFormat::Pptx, op.clone());
    let blocks = blocks_of(&saved, "deck.pptx");
    assert_eq!(blocks[0].bounds_emu, Some([900, 800, 700, 600]));
    assert_eq!(blocks[0].text, "Old title");
    let locked = xml.replace(
        "<p:cNvSpPr/>",
        r#"<p:cNvSpPr><a:spLocks noMove="1"/></p:cNvSpPr>"#,
    );
    assert!(matches!(
        apply_err(&pack(&locked), DocumentFormat::Pptx, op),
        DocError::Unsupported(_)
    ));
}

#[test]
fn docx_write_blank_paragraphs_preserves_properties() {
    let bytes = package(&[(
        "word/document.xml",
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p/><w:p><w:pPr><w:jc w:val="center"/></w:pPr></w:p></w:body></w:document>"#,
    )]);
    let edits = [
        office::Edit {
            id: 0,
            text: "第一段".into(),
        },
        office::Edit {
            id: 1,
            text: "中文 & <文字>".into(),
        },
    ];
    let (out, _) = office::process(&bytes, "sample.docx", &edits).unwrap();
    let blocks = blocks_of(&out, "sample.docx");
    assert_eq!(blocks[0].text, edits[0].text);
    assert_eq!(blocks[1].text, edits[1].text);
    assert_eq!(blocks[1].alignment.as_deref(), Some("center"));
}
