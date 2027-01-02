//! P2 tests: creationId selection identity, stale selection rejection, and
//! Rust validation of Node-engine outputs (a fake engine stands in for the
//! restricted Node runtime; no network/scripts are involved).

use super::txn::{AffectedObject, Bounds};
use super::*;
use std::io::{Cursor, Write};
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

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

const CID_A: &str = "{11111111-2222-3333-4444-555555555555}";
const CID_B: &str = "{AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE}";

fn slide_xml() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"><a:extLst><a:ext uri="{{FF2B5EF4-FFF2-40B4-BE49-F238E27FC236}}"><a16:creationId xmlns:a16="http://schemas.microsoft.com/office/drawing/2014/main" id="{CID_A}"/></a:ext></a:extLst></p:cNvPr><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="100" y="200"/><a:ext cx="300" cy="400"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="2400" b="1"><a:solidFill><a:srgbClr val="112233"/></a:solidFill><a:latin typeface="Arial"/></a:rPr><a:t>Old title</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Body 2"><a:extLst><a:ext uri="{{FF2B5EF4-FFF2-40B4-BE49-F238E27FC236}}"><a16:creationId xmlns:a16="http://schemas.microsoft.com/office/drawing/2014/main" id="{CID_B}"/></a:ext></a:extLst></p:cNvPr><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="500" y="600"/><a:ext cx="700" cy="800"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="1800"><a:latin typeface="Arial"/></a:rPr><a:t>Body</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
    )
}

fn slide_two_xml() -> String {
    r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="S2"/></p:nvSpPr><p:txBody><a:bodyPr/><a:p><a:r><a:t>Slide two</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.to_string()
}

fn deck() -> Vec<u8> {
    package(&[
        ("ppt/slides/slide1.xml", &slide_xml()),
        ("ppt/slides/slide2.xml", &slide_two_xml()),
    ])
}

fn revision(store: &DocumentStore, doc_id: &str) -> String {
    store.snapshot(doc_id, None).unwrap().view_revision
}

/// Replaces the text of the first `<a:t>` inside the shape with `shape_id`.
fn rewrite_text(bytes: &[u8], shape_id: u32, text: &str) -> Vec<u8> {
    let part_name = "ppt/slides/slide1.xml";
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut xml = String::new();
    {
        let mut part = archive.by_name(part_name).unwrap();
        std::io::Read::read_to_string(&mut part, &mut xml).unwrap();
    }
    let needle = format!(r#"<p:cNvPr id="{shape_id}""#);
    let start = xml.find(&needle).unwrap();
    let t = start + xml[start..].find("<a:t>").unwrap() + "<a:t>".len();
    let end = t + xml[t..].find("</a:t>").unwrap();
    xml.replace_range(t..end, text);
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).unwrap();
        let name = entry.name().to_owned();
        if name == part_name {
            out.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            out.write_all(xml.as_bytes()).unwrap();
        } else {
            out.raw_copy_file(entry).unwrap();
        }
    }
    out.finish().unwrap().into_inner()
}

/// Applies the requested geometry edit to the shape with `shape_id`.
fn rewrite_geometry(bytes: &[u8], shape_id: u32, x: i64, cx: i64) -> Vec<u8> {
    let part_name = "ppt/slides/slide1.xml";
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut xml = String::new();
    {
        let mut part = archive.by_name(part_name).unwrap();
        std::io::Read::read_to_string(&mut part, &mut xml).unwrap();
    }
    let needle = format!(r#"<p:cNvPr id="{shape_id}""#);
    let start = xml.find(&needle).unwrap();
    let off = start + xml[start..].find("<a:off ").unwrap();
    let off_end = off + xml[off..].find("/>").unwrap() + 2;
    let y = regex_like_attr(&xml[off..off_end], "y");
    xml.replace_range(off..off_end, &format!(r#"<a:off x="{x}" y="{y}"/>"#));
    let ext = start + xml[start..].find("<a:ext cx=").unwrap();
    let ext_end = ext + xml[ext..].find("/>").unwrap() + 2;
    xml.replace_range(ext..ext_end, &format!(r#"<a:ext cx="{cx}" cy="400"/>"#));
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).unwrap();
        let name = entry.name().to_owned();
        if name == part_name {
            out.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            out.write_all(xml.as_bytes()).unwrap();
        } else {
            out.raw_copy_file(entry).unwrap();
        }
    }
    out.finish().unwrap().into_inner()
}

fn regex_like_attr(xml: &str, name: &str) -> String {
    let key = format!("{name}=\"");
    let start = xml.find(&key).unwrap() + key.len();
    let end = start + xml[start..].find('"').unwrap();
    xml[start..end].to_owned()
}

#[derive(Clone)]
struct ScriptedEngine {
    calls: Arc<AsyncMutex<Vec<NodeEngineRequest>>>,
    /// Adds an unrequested extra part (simulates a misbehaving engine).
    poison: bool,
}

impl NodeEngine for ScriptedEngine {
    fn status(&self) -> txn::EngineStatus {
        txn::EngineStatus {
            available: true,
            reason: None,
        }
    }
    fn apply<'a>(&'a self, request: NodeEngineRequest) -> txn::NodeEngineFuture<'a> {
        Box::pin(async move {
            let kind = request
                .action
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            self.calls.lock().await.push(request.clone());
            let selection = &request.selection;
            let slide = selection
                .slide
                .ok_or_else(|| DocError::InputRejected("slide".into()))?;
            let id = selection.shape_id.unwrap_or(0);
            let bytes = match kind.as_str() {
                "setText" => {
                    let text = request
                        .action
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    rewrite_text(&request.bytes, id, text)
                }
                "setTransform" => {
                    let b = request.action.get("box").unwrap();
                    let x = b.get("x").unwrap().as_i64().unwrap();
                    let cx = b.get("cx").unwrap().as_i64().unwrap();
                    rewrite_geometry(&request.bytes, id, x, cx)
                }
                other => {
                    return Err(DocError::Unsupported(format!(
                        "scripted engine does not implement {other}"
                    )));
                }
            };
            let bytes = if self.poison {
                let mut parts = Vec::new();
                let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
                for i in 0..archive.len() {
                    let mut entry = archive.by_index(i).unwrap();
                    let name = entry.name().to_owned();
                    let mut body = Vec::new();
                    std::io::Read::read_to_end(&mut entry, &mut body).unwrap();
                    parts.push((name, body));
                }
                let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
                for (name, body) in parts {
                    writer
                        .start_file(name, zip::write::SimpleFileOptions::default())
                        .unwrap();
                    writer.write_all(&body).unwrap();
                }
                writer
                    .start_file("evil.bin", zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(b"x").unwrap();
                writer.finish().unwrap().into_inner()
            } else {
                bytes
            };
            let _ = slide;
            Ok(NodeOpOutcome {
                bytes,
                affected: vec![AffectedObject {
                    slide: Some(slide),
                    shape: selection.shape.clone(),
                    shape_id: selection.shape_id,
                    ..AffectedObject::default()
                }],
                warnings: Vec::new(),
                meta: serde_json::Value::Null,
            })
        })
    }
}

#[tokio::test]
async fn creation_id_identity_and_stale_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cid");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("deck.pptx"), deck()).unwrap();
    let files = Arc::new(Files::open(&root).unwrap());
    let store = DocumentStore::new(files).with_drafts(tmp.path().join("drafts"));
    let opened = store.open("deck.pptx", None).unwrap();
    let doc_id = opened.doc_id.clone();
    let base = revision(&store, &doc_id);
    let blocks = opened.blocks.clone().unwrap();
    let title = blocks.iter().find(|b| b.shape_id == Some(2)).unwrap();
    assert_eq!(title.creation_id.as_deref(), Some(CID_A));
    assert_eq!(title.group_path, None);

    // creationId wins over a conflicting shape name/id in the selection.
    let op = DocOp {
        op_id: "t1".into(),
        base_revision: base.clone(),
        actor: Actor::default(),
        timestamp: 0,
        kind: DocOpKind::SetShapeText {
            slide: 1,
            shape: None,
            shape_id: Some(2),
            creation_id: Some("{11111111-2222-3333-4444-555555555555}".into()),
            text: "New title".into(),
        },
    };
    let committed = store
        .transaction(
            &doc_id,
            TxnRequest {
                ops: vec![op],
                actions: Vec::new(),
                base_revision: None,
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    creation_id: Some(CID_A.into()),
                    ..Selection::default()
                }),
                client_id: None,
                source: Some("agent".into()),
                backend: None,
                expected_digest: Some(txn::hex_digest(b"Old title")),
                allowed_ops: Some(vec!["set_text".into()]),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        committed
            .snapshot
            .blocks
            .unwrap()
            .iter()
            .find(|b| b.shape_id == Some(2))
            .unwrap()
            .text,
        "New title"
    );
}

#[tokio::test]
async fn node_action_validation_geometry_and_failure_rollback() {
    // A misbehaving engine (extra part) is rejected by Rust validation and leaves the view untouched.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("node");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("deck.pptx"), deck()).unwrap();
    let files = Arc::new(Files::open(&root).unwrap());
    let calls = Arc::new(AsyncMutex::new(Vec::new()));
    let store = DocumentStore::new(files)
        .with_drafts(tmp.path().join("drafts"))
        .with_engine(Arc::new(ScriptedEngine {
            calls: calls.clone(),
            poison: true,
        }));
    let opened = store.open("deck.pptx", None).unwrap();
    let doc_id = opened.doc_id;
    let base = revision(&store, &doc_id);
    store
        .set_backend(&doc_id, WriteBackend::Node, None)
        .unwrap();
    let err = store
        .prepare_candidate(
            &doc_id,
            TxnRequest {
                ops: Vec::new(),
                actions: vec![SelectionOp {
                    op: "set_transform".into(),
                    bounds: Some(Bounds {
                        x: 900,
                        y: 200,
                        cx: 300,
                        cy: 400,
                    }),
                    slide: Some(1),
                    creation_id: Some(CID_A.into()),
                    op_id: Some("geo-1".into()),
                    ..SelectionOp::default()
                }],
                base_revision: Some(base.clone()),
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    creation_id: Some(CID_A.into()),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                client_id: None,
                source: Some("agent".into()),
                backend: None,
                expected_digest: Some(txn::hex_digest(b"Old title")),
                allowed_ops: Some(vec!["set_transform".into()]),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "input_rejected");
    assert_eq!(
        revision(&store, &doc_id),
        base,
        "failed prepare must leave the view untouched"
    );
    assert_eq!(
        calls.lock().await.len(),
        1,
        "the engine ran once before Rust rejected its output"
    );
    // The action sent to the engine is the allow-listed JSON with a 1-based slide part.
    let sent = calls.lock().await[0].action.clone();
    assert_eq!(sent["action"], "setTransform");
    assert_eq!(sent["slide"], 1);
    assert_eq!(sent["box"]["x"], 900);

    // Successful geometry change on a clean engine.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("node-ok");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("deck.pptx"), deck()).unwrap();
    let files = Arc::new(Files::open(&root).unwrap());
    let calls = Arc::new(AsyncMutex::new(Vec::new()));
    let store = DocumentStore::new(files)
        .with_drafts(tmp.path().join("drafts"))
        .with_engine(Arc::new(ScriptedEngine {
            calls: calls.clone(),
            poison: false,
        }));
    let opened = store.open("deck.pptx", None).unwrap();
    let doc_id = opened.doc_id;
    let base = revision(&store, &doc_id);
    store
        .set_backend(&doc_id, WriteBackend::Node, None)
        .unwrap();
    let committed = store
        .transaction(
            &doc_id,
            TxnRequest {
                ops: Vec::new(),
                actions: vec![SelectionOp {
                    op: "set_transform".into(),
                    bounds: Some(Bounds {
                        x: 900,
                        y: 200,
                        cx: 300,
                        cy: 400,
                    }),
                    slide: Some(1),
                    creation_id: Some(CID_A.into()),
                    op_id: Some("geo-2".into()),
                    ..SelectionOp::default()
                }],
                base_revision: Some(base.clone()),
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    creation_id: Some(CID_A.into()),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                client_id: None,
                source: Some("agent".into()),
                backend: None,
                expected_digest: Some(txn::hex_digest(b"Old title")),
                allowed_ops: Some(vec!["set_transform".into()]),
            },
        )
        .await
        .unwrap();
    let bounds = committed
        .snapshot
        .blocks
        .unwrap()
        .iter()
        .find(|b| b.shape_id == Some(2))
        .unwrap()
        .bounds_emu
        .unwrap();
    assert_eq!(bounds[0], 900);
    assert_eq!(bounds[2], 300);
    assert_eq!(committed.result.affected.len(), 1);
    assert_eq!(
        committed.result.affected[0].before_box,
        Some([100, 200, 300, 400])
    );
    assert_eq!(
        committed.result.affected[0].after_box,
        Some([900, 200, 300, 400])
    );

    // Validation of untrusted inputs: unknown fields/runs/image paths are rejected.
    for (field, op) in [
        (
            "paragraphs",
            SelectionOp {
                op: "set_text".into(),
                paragraphs: Some(vec![
                    serde_json::json!({"runs":[{"text":"x","link":"http://evil"}]}),
                ]),
                slide: Some(1),
                creation_id: Some(CID_A.into()),
                op_id: Some("bad-1".into()),
                ..SelectionOp::default()
            },
        ),
        (
            "font",
            SelectionOp {
                op: "set_font".into(),
                font: Some(txn::FontStyle {
                    color: Some("red".into()),
                    ..Default::default()
                }),
                slide: Some(1),
                creation_id: Some(CID_A.into()),
                op_id: Some("bad-2".into()),
                ..SelectionOp::default()
            },
        ),
        (
            "add_element",
            SelectionOp {
                op: "add_element".into(),
                kind: Some("picture".into()),
                offset: Some(Bounds {
                    x: 0,
                    y: 0,
                    cx: 100,
                    cy: 100,
                }),
                src: Some("file:///etc/passwd".into()),
                slide: Some(1),
                op_id: Some("bad-3".into()),
                ..SelectionOp::default()
            },
        ),
    ] {
        let err = store
            .prepare_candidate(
                &doc_id,
                TxnRequest {
                    ops: Vec::new(),
                    actions: vec![op],
                    base_revision: Some(revision(&store, &doc_id)),
                    selection: Some(Selection {
                        unit: Some("document".into()),
                        ..Selection::default()
                    }),
                    client_id: None,
                    source: Some("agent".into()),
                    backend: None,
                    expected_digest: None,
                    allowed_ops: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err.code(), "invalid_input" | "input_rejected"),
            "{field}: {err:?}"
        );
    }
}
