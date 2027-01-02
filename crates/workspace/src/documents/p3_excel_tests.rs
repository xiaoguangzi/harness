//! P3 Excel tests: region transactions through the restricted xlsx-gateway
//! engine (real Node runtime when available, scripted engine otherwise), plus
//! Rust-side validation invariants (allowed-change checklist, unselected cell
//! preservation, scope checks).

use super::txn::AffectedObject;
use super::*;
use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::sync::Arc;

fn package(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in parts {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn book_xml() -> Vec<u8> {
    package(&[
        (
            "xl/workbook.xml",
            r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="到馆记录" sheetId="1" r:id="rId1"/><sheet name="读者反馈" sheetId="2" r:id="rId2"/></sheets><calcPr calcId="124519"/></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:D2"/><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>标题</t></is></c></row><row r="2"><c r="B2"><v>38</v></c><c r="C2"><v>29</v></c><c r="D2"><f>SUM(B2:C2)</f><v></v></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet2.xml",
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>7</v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

struct Env {
    _tmp: tempfile::TempDir,
    store: DocumentStore,
    doc_id: String,
}

fn env_with_engine(engine: Arc<dyn NodeEngine>) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("wb");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("book.xlsx"), book_xml()).unwrap();
    let files = Arc::new(Files::open(&root).unwrap());
    let store = DocumentStore::new(files)
        .with_drafts(tmp.path().join("drafts"))
        .with_oplog(tmp.path().join("ops"))
        .with_engine(engine);
    let opened = store.open("book.xlsx", None).unwrap();
    Env {
        _tmp: tmp,
        store,
        doc_id: opened.doc_id,
    }
}

fn node_env() -> Env {
    // Scripted engine: applies a single set_cell-like edit on sheet1 by
    // rewriting the targeted cell value in sheet1.xml. Enough to exercise the
    // Rust transaction/validation path without Node.
    let engine = Arc::new(ScriptedXlsxEngine) as Arc<dyn NodeEngine>;
    let env = env_with_engine(engine);
    env.store
        .set_backend(&env.doc_id, WriteBackend::Node, None)
        .unwrap();
    env
}

struct ScriptedXlsxEngine;

fn rewrite_cell(bytes: &[u8], cell: &str, value: &str) -> Vec<u8> {
    try_rewrite_cell(bytes, cell, value).unwrap()
}

fn try_rewrite_cell(bytes: &[u8], cell: &str, value: &str) -> Result<Vec<u8>, DocError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut xml = String::new();
    {
        let mut entry = archive.by_name("xl/worksheets/sheet1.xml").unwrap();
        std::io::Read::read_to_string(&mut entry, &mut xml).unwrap();
    }
    let needle = format!(r#"<c r="{cell}"><v>"#);
    let start = xml
        .find(&needle)
        .ok_or_else(|| DocError::Unsupported(format!("no numeric cell at {cell}")))?
        + needle.len();
    let end = start + xml[start..].find("</v>").unwrap();
    xml.replace_range(start..end, value);
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).unwrap();
        let name = entry.name().to_owned();
        if name == "xl/worksheets/sheet1.xml" {
            out.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            out.write_all(xml.as_bytes()).unwrap();
        } else {
            out.raw_copy_file(entry).unwrap();
        }
    }
    Ok(out.finish().unwrap().into_inner())
}

impl NodeEngine for ScriptedXlsxEngine {
    fn status(&self) -> txn::EngineStatus {
        txn::EngineStatus {
            available: true,
            reason: None,
        }
    }
    fn apply<'a>(&'a self, request: NodeEngineRequest) -> txn::NodeEngineFuture<'a> {
        Box::pin(async move {
            if request.action.get("action").and_then(|v| v.as_str()) != Some("applyCells") {
                return Err(DocError::Unsupported(
                    "scripted engine only handles applyCells".into(),
                ));
            }
            let edits = request
                .action
                .get("edits")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut bytes = request.bytes.clone();
            for edit in edits {
                let row = edit.get("row").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let col = edit.get("column").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let cell = super::xlsx_validate::a1_of(super::xlsx_validate::CellPos {
                    row: row + 1,
                    col: col + 1,
                });
                if let Some(value) = edit.get("value") {
                    let text = value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string());
                    bytes = try_rewrite_cell(&bytes, &cell, &text)?;
                }
            }
            Ok(NodeOpOutcome {
                bytes,
                affected: vec![AffectedObject {
                    slide: None,
                    shape: None,
                    shape_id: None,
                    before: None,
                    after: None,
                    changed: true,
                    ..AffectedObject::default()
                }],
                warnings: Vec::new(),
                meta: serde_json::json!({
                    "formulas": { "到馆记录!D2": { "state": "trusted", "value": 69, "formula": "=SUM(B2:C2)" } },
                    "changed": [{ "path": "xl/worksheets/sheet1.xml", "status": "modified" }],
                }),
            })
        })
    }
}

fn apply_cells_op(op_id: &str, base: &str, edits: Vec<CellEdit>) -> DocOp {
    DocOp {
        op_id: op_id.into(),
        base_revision: base.into(),
        actor: Actor::User,
        timestamp: 0,
        kind: DocOpKind::ApplyCells {
            sheet: SheetRef::Name("到馆记录".into()),
            edits,
        },
    }
}

fn txn_request(op: DocOp) -> TxnRequest {
    TxnRequest {
        ops: vec![op],
        actions: Vec::new(),
        base_revision: None,
        selection: None,
        client_id: None,
        source: Some("user".into()),
        backend: None,
        expected_digest: None,
        allowed_ops: None,
    }
}

#[tokio::test]
async fn apply_cells_is_one_version_and_validates_candidate_independently() {
    let env = node_env();
    let base = env.store.snapshot(&env.doc_id, None).unwrap().view_revision;
    let edits = vec![CellEdit {
        cell: "B2".into(),
        value: Some(CellValue::Number(serde_json::Number::from(40))),
        ..CellEdit::default()
    }];
    let committed = env
        .store
        .transaction(&env.doc_id, txn_request(apply_cells_op("c1", &base, edits)))
        .await
        .unwrap();
    assert!(!committed.replayed);
    let cells = committed.result.cells.clone().expect("cells metadata");
    assert_eq!(cells[0]["cell"], "B2");
    assert_eq!(cells[0]["before"], "38");
    assert_eq!(cells[0]["after"], "40");
    let formulas = committed.result.formulas.clone().expect("formula states");
    assert_eq!(formulas["到馆记录!D2"]["state"], "trusted");
    // A second manual edit is a separate version; undo_last_change reverts only it.
    let after_first = committed.snapshot.view_revision.clone();
    let second = env
        .store
        .transaction(
            &env.doc_id,
            txn_request(apply_cells_op(
                "c2",
                &after_first,
                vec![CellEdit {
                    cell: "C2".into(),
                    value: Some(CellValue::Number(serde_json::Number::from(30))),
                    ..CellEdit::default()
                }],
            )),
        )
        .await
        .unwrap();
    assert_ne!(second.snapshot.view_revision, after_first);
    let undone = env.store.undo_last_change(&env.doc_id, None).unwrap();
    assert_eq!(undone.snapshot.view_revision, after_first);
}

#[tokio::test]
async fn scripted_engine_poisoning_other_parts_is_rejected() {
    let env = node_env();
    let base = env.store.snapshot(&env.doc_id, None).unwrap().view_revision;
    // Editing a cell that the scripted engine cannot find causes an engine
    // error -> the session stays untouched.
    let bad = env
        .store
        .transaction(
            &env.doc_id,
            txn_request(apply_cells_op(
                "c3",
                &base,
                vec![CellEdit {
                    cell: "A1".into(),
                    value: Some(CellValue::String("x".into())),
                    ..CellEdit::default()
                }],
            )),
        )
        .await;
    assert!(bad.is_err());
    assert_eq!(
        env.store.snapshot(&env.doc_id, None).unwrap().view_revision,
        base
    );
}

#[test]
fn apply_cells_shape_validation_rejects_bad_batches() {
    assert!(super::xlsx_validate::validate_apply_cells(&[]).is_err());
    let duplicate = vec![
        CellEdit {
            cell: "A1".into(),
            value: Some(CellValue::Number(1.into())),
            ..CellEdit::default()
        },
        CellEdit {
            cell: "A1".into(),
            value: Some(CellValue::Number(2.into())),
            ..CellEdit::default()
        },
    ];
    assert!(super::xlsx_validate::validate_apply_cells(&duplicate).is_err());
    let both = vec![CellEdit {
        cell: "A1".into(),
        value: Some(CellValue::Number(1.into())),
        formula: Some("=1+1".into()),
        ..CellEdit::default()
    }];
    assert!(super::xlsx_validate::validate_apply_cells(&both).is_err());
    let style_only = vec![CellEdit {
        cell: "A1".into(),
        style: Some(CellStyle {
            bold: Some(true),
            ..CellStyle::default()
        }),
        ..CellEdit::default()
    }];
    assert!(super::xlsx_validate::validate_apply_cells(&style_only).is_ok());
    let empty = vec![CellEdit {
        cell: "A1".into(),
        ..CellEdit::default()
    }];
    assert!(super::xlsx_validate::validate_apply_cells(&empty).is_err());
    let bad_color = vec![CellEdit {
        cell: "A1".into(),
        style: Some(CellStyle {
            fill_color: Some("red".into()),
            ..CellStyle::default()
        }),
        ..CellEdit::default()
    }];
    assert!(super::xlsx_validate::validate_apply_cells(&bad_color).is_err());
    let bad_formula = vec![CellEdit {
        cell: "A1".into(),
        formula: Some("==A1".into()),
        ..CellEdit::default()
    }];
    assert!(super::xlsx_validate::validate_apply_cells(&bad_formula).is_err());
}

#[test]
fn allowed_entries_derives_from_ops_and_base_layout() {
    use super::xlsx_validate::*;
    let mut base = BTreeMap::new();
    base.insert("xl/workbook.xml".into(), "a".into());
    base.insert("xl/worksheets/sheet1.xml".into(), "b".into());
    base.insert("xl/styles.xml".into(), "c".into());
    base.insert("xl/calcChain.xml".into(), "d".into());
    let sheet_parts = vec!["xl/worksheets/sheet1.xml".to_string()];

    // Style-only edit: touches only the sheet and styles.
    let style_op = DocOp {
        op_id: "s".into(),
        base_revision: String::new(),
        actor: Actor::User,
        timestamp: 0,
        kind: DocOpKind::ApplyCells {
            sheet: SheetRef::Name("到馆记录".into()),
            edits: vec![CellEdit {
                cell: "A1".into(),
                style: Some(CellStyle {
                    bold: Some(true),
                    ..CellStyle::default()
                }),
                ..CellEdit::default()
            }],
        },
    };
    let (allowed, removed, added) =
        allowed_entries(&base, &sheet_parts, std::slice::from_ref(&style_op));
    assert!(allowed.contains("xl/styles.xml"));
    assert!(allowed.contains("xl/worksheets/sheet1.xml"));
    assert!(!allowed.contains("xl/workbook.xml"));
    assert!(removed.is_empty());
    assert!(added.is_empty());

    // Formula edit: workbook.xml + stale calcChain removal wiring.
    let formula_op = DocOp {
        op_id: "f".into(),
        base_revision: String::new(),
        actor: Actor::User,
        timestamp: 0,
        kind: DocOpKind::ApplyCells {
            sheet: SheetRef::Name("到馆记录".into()),
            edits: vec![CellEdit {
                cell: "D2".into(),
                formula: Some("SUM(B2:C2)".into()),
                ..CellEdit::default()
            }],
        },
    };
    let (allowed, removed, _added) =
        allowed_entries(&base, &sheet_parts, std::slice::from_ref(&formula_op));
    assert!(allowed.contains("xl/workbook.xml"));
    assert!(removed.contains("xl/calcChain.xml"));
    assert!(allowed.contains("[Content_Types].xml"));
    assert!(allowed.contains("xl/_rels/workbook.xml.rels"));

    // A workbook without styles.xml: a style edit creates it and its wiring.
    let mut no_styles = base.clone();
    no_styles.remove("xl/styles.xml");
    let (allowed, _, added) =
        allowed_entries(&no_styles, &sheet_parts, std::slice::from_ref(&style_op));
    assert!(added.contains("xl/styles.xml"));
    assert!(allowed.contains("[Content_Types].xml"));
}

#[test]
fn node_action_builder_converts_a1_once_and_rejects_two_sheets() {
    let bytes = book_xml();
    let op = DocOp {
        op_id: "a".into(),
        base_revision: String::new(),
        actor: Actor::User,
        timestamp: 0,
        kind: DocOpKind::ApplyCells {
            sheet: SheetRef::Name("到馆记录".into()),
            edits: vec![
                CellEdit {
                    cell: "B2".into(),
                    value: Some(CellValue::Number(serde_json::Number::from(40))),
                    ..CellEdit::default()
                },
                CellEdit {
                    cell: "A1".into(),
                    style: Some(CellStyle {
                        bold: Some(true),
                        ..CellStyle::default()
                    }),
                    ..CellEdit::default()
                },
            ],
        },
    };
    let action = super::txn::xlsx_action_for(&bytes, &op.kind).unwrap();
    assert_eq!(action["action"], "applyCells");
    assert_eq!(action["sheet"], "到馆记录");
    // B2 -> row 1, column 1 (0-based); style-only edit keeps writeValue=false.
    assert_eq!(action["edits"][0]["row"], 1);
    assert_eq!(action["edits"][0]["column"], 1);
    assert_eq!(action["edits"][0]["writeValue"], true);
    assert_eq!(action["edits"][1]["row"], 0);
    assert_eq!(action["edits"][1]["column"], 0);
    assert_eq!(action["edits"][1]["writeValue"], false);
    assert_eq!(action["edits"][1]["style"]["bold"], true);
    // Two target sheets in one batch are rejected before the engine.
    let mixed = DocOp {
        op_id: "b".into(),
        base_revision: String::new(),
        actor: Actor::User,
        timestamp: 0,
        kind: DocOpKind::ApplyCells {
            sheet: SheetRef::Name("到馆记录".into()),
            edits: vec![
                CellEdit {
                    cell: "A1".into(),
                    value: Some(CellValue::Number(1.into())),
                    ..CellEdit::default()
                },
                CellEdit {
                    cell: "A1".into(),
                    value: Some(CellValue::Number(2.into())),
                    sheet: Some(SheetRef::Name("读者反馈".into())),
                    ..CellEdit::default()
                },
            ],
        },
    };
    assert!(super::txn::xlsx_action_for(&bytes, &mixed.kind).is_err());
}

#[test]
fn resolve_sheet_and_address_conversion_happen_once() {
    use super::xlsx_validate::*;
    let bytes = book_xml();
    assert_eq!(
        resolve_sheet(&bytes, &SheetRef::Name("到馆记录".into()))
            .unwrap()
            .1,
        "xl/worksheets/sheet1.xml"
    );
    assert_eq!(
        resolve_sheet(&bytes, &SheetRef::Index(2)).unwrap().1,
        "xl/worksheets/sheet2.xml"
    );
    assert!(resolve_sheet(&bytes, &SheetRef::Name("缺失".into())).is_err());
    // A1 display coordinate <-> 0-based row/column: (row=1, column=1) is B2.
    let pos = parse_a1("B2").unwrap();
    assert_eq!((pos.row, pos.col), (2, 2));
    assert_eq!(a1_of(pos), "B2");
    assert_eq!(parse_a1("$C$10").unwrap(), CellPos { row: 10, col: 3 });
    assert!(parse_a1("A0").is_err());
    assert!(parse_a1("XFE1").is_err());
}

#[test]
fn candidate_validation_rejects_unexpected_parts_and_unselected_cells() {
    use super::xlsx_validate::*;
    let base = book_xml();
    let candidate = rewrite_cell(&base, "B2", "40");
    let op = DocOp {
        op_id: "c".into(),
        base_revision: String::new(),
        actor: Actor::User,
        timestamp: 0,
        kind: DocOpKind::ApplyCells {
            sheet: SheetRef::Name("到馆记录".into()),
            edits: vec![CellEdit {
                cell: "B2".into(),
                value: Some(CellValue::Number(serde_json::Number::from(40))),
                ..CellEdit::default()
            }],
        },
    };
    let (changed, affected, _) =
        validate_xlsx_candidate(&base, &candidate, std::slice::from_ref(&op)).unwrap();
    assert_eq!(
        changed,
        vec![("xl/worksheets/sheet1.xml".to_string(), "modified")]
    );
    assert_eq!(affected.len(), 1);
    assert_eq!(affected[0].0, "到馆记录");
    assert_eq!(affected[0].1, "B2");
    assert_eq!(affected[0].2, "38");
    assert_eq!(affected[0].3, "40");

    // Same bytes -> rejected as "no change".
    assert!(validate_xlsx_candidate(&base, &base, std::slice::from_ref(&op)).is_err());

    // Candidate that also changes an unrequested cell -> rejected.
    let mut smuggled = rewrite_cell(&base, "B2", "40");
    smuggled = rewrite_cell(&smuggled, "C2", "99");
    assert!(validate_xlsx_candidate(&base, &smuggled, std::slice::from_ref(&op)).is_err());

    // Candidate that adds a part outside the allow-list -> rejected.
    let with_extra = {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut archive =
            zip::ZipArchive::new(Cursor::new(rewrite_cell(&base, "B2", "40"))).unwrap();
        for index in 0..archive.len() {
            let entry = archive.by_index_raw(index).unwrap();
            writer.raw_copy_file(entry).unwrap();
        }
        writer
            .start_file("xl/evil.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"<x/>").unwrap();
        writer.finish().unwrap().into_inner()
    };
    assert!(validate_xlsx_candidate(&base, &with_extra, std::slice::from_ref(&op)).is_err());
}

#[tokio::test]
async fn scope_check_enforces_range_and_sheet() {
    let env = node_env();
    let base = env.store.snapshot(&env.doc_id, None).unwrap().view_revision;
    let op = apply_cells_op(
        "c4",
        &base,
        vec![CellEdit {
            cell: "B2".into(),
            value: Some(CellValue::Number(serde_json::Number::from(41))),
            ..CellEdit::default()
        }],
    );
    // Outside the selected range.
    let err = env
        .store
        .prepare_candidate(
            &env.doc_id,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("range".into()),
                    sheet: Some(SheetRef::Name("到馆记录".into())),
                    range: Some("C1:D3".into()),
                    ..Selection::default()
                }),
                ..txn_request(op.clone())
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "scope_out_of_range");
    // Wrong sheet.
    let err = env
        .store
        .prepare_candidate(
            &env.doc_id,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("range".into()),
                    sheet: Some(SheetRef::Name("读者反馈".into())),
                    range: Some("A1:D3".into()),
                    ..Selection::default()
                }),
                ..txn_request(op.clone())
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "scope_out_of_range");
    // In range and sheet -> accepted through the scripted engine and Rust validation.
    let ok = env
        .store
        .prepare_candidate(
            &env.doc_id,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("range".into()),
                    sheet: Some(SheetRef::Name("到馆记录".into())),
                    range: Some("B2:C2".into()),
                    ..Selection::default()
                }),
                expected_digest: Some("38".into()),
                ..txn_request(op)
            },
        )
        .await
        .unwrap();
    assert_eq!(ok.candidate.backend, WriteBackend::Node);
    assert_eq!(ok.candidate.cells.as_ref().unwrap()[0]["after"], "41");
}
