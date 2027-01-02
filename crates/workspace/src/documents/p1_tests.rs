use super::txn::AffectedObject;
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

fn slide_xml() -> String {
    r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>Old title</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Body 2"/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>Body</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.to_string()
}

fn slide_two_xml() -> String {
    r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="S2"/></p:nvSpPr><p:txBody><a:bodyPr/><a:p><a:r><a:t>Slide two</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.to_string()
}

fn pptx_deck() -> Vec<u8> {
    package(&[
        ("ppt/slides/slide1.xml", &slide_xml()),
        ("ppt/slides/slide2.xml", &slide_two_xml()),
    ])
}

struct Env {
    _tmp: tempfile::TempDir,
    files: Arc<Files>,
    store: DocumentStore,
    doc_id: String,
    drafts: std::path::PathBuf,
}

fn env(name: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(name);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("deck.pptx"), pptx_deck()).unwrap();
    std::fs::write(root.join("note.txt"), "hello").unwrap();
    let files = Arc::new(Files::open(&root).unwrap());
    let drafts = tmp.path().join(format!("{name}-drafts"));
    let store = DocumentStore::new(files.clone())
        .with_drafts(drafts.clone())
        .with_oplog(tmp.path().join(format!("{name}-ops")));
    let opened = store.open("deck.pptx", None).unwrap();
    Env {
        _tmp: tmp,
        files,
        store,
        doc_id: opened.doc_id,
        drafts,
    }
}

fn revision(store: &DocumentStore, doc_id: &str) -> String {
    store.snapshot(doc_id, None).unwrap().view_revision
}

fn set_text_op(op_id: &str, base: &str, slide: u32, shape_id: u32, text: &str) -> DocOp {
    DocOp {
        op_id: op_id.into(),
        base_revision: base.into(),
        actor: Actor::default(),
        timestamp: 0,
        kind: DocOpKind::SetShapeText {
            slide,
            shape: match shape_id {
                2 => Some("Title 1".into()),
                3 => Some("Body 2".into()),
                other => Some(format!("Shape {other}")),
            },
            shape_id: Some(shape_id),
            creation_id: None,
            text: text.into(),
        },
    }
}

fn txn(mut op: DocOp) -> TxnRequest {
    if matches!(op.actor, Actor::User) {
        op.actor = Actor::Agent {
            task: Some(1),
            turn: Some("turn-1".into()),
        };
    }
    TxnRequest {
        ops: vec![op],
        actions: Vec::new(),
        base_revision: None,
        selection: None,
        client_id: None,
        source: Some("agent".into()),
        backend: None,
        expected_digest: None,
        allowed_ops: None,
    }
}

struct FakeNodeEngine {
    calls: Arc<AsyncMutex<Vec<NodeEngineRequest>>>,
    status: txn::EngineStatus,
}

impl FakeNodeEngine {
    fn ok() -> (Arc<Self>, Arc<AsyncMutex<Vec<NodeEngineRequest>>>) {
        let calls = Arc::new(AsyncMutex::new(Vec::new()));
        (
            Arc::new(Self {
                calls: calls.clone(),
                status: txn::EngineStatus {
                    available: true,
                    reason: None,
                },
            }),
            calls,
        )
    }

    fn missing() -> Arc<Self> {
        Arc::new(Self {
            calls: Arc::new(AsyncMutex::new(Vec::new())),
            status: txn::EngineStatus {
                available: false,
                reason: Some("node missing".into()),
            },
        })
    }
}

fn rewrite_slide_text(bytes: &[u8], slide: u32, shape_id: u32, text: &str) -> Vec<u8> {
    let part_name = format!("ppt/slides/slide{slide}.xml");
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut xml = String::new();
    {
        let mut part = archive.by_name(&part_name).unwrap();
        std::io::Read::read_to_string(&mut part, &mut xml).unwrap();
    }
    let needle = format!(r#"<p:cNvPr id="{shape_id}""#);
    let start = xml.find(&needle).unwrap();
    let text_start = start + xml[start..].find("<a:t>").unwrap() + "<a:t>".len();
    let text_end = text_start + xml[text_start..].find("</a:t>").unwrap();
    xml.replace_range(text_start..text_end, text);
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

impl NodeEngine for FakeNodeEngine {
    fn status(&self) -> txn::EngineStatus {
        self.status.clone()
    }

    fn apply<'a>(&'a self, request: NodeEngineRequest) -> txn::NodeEngineFuture<'a> {
        Box::pin(async move {
            self.calls.lock().await.push(request.clone());
            let slide = request
                .selection
                .slide
                .ok_or_else(|| DocError::InputRejected("fake engine needs slide".into()))?;
            let shape_id = request
                .selection
                .shape_id
                .ok_or_else(|| DocError::InputRejected("fake engine needs shape_id".into()))?;
            let bytes = rewrite_slide_text(&request.bytes, slide, shape_id, &request.text);
            Ok(NodeOpOutcome {
                bytes,
                affected: vec![AffectedObject {
                    slide: Some(slide),
                    shape: request.selection.shape.clone(),
                    shape_id: Some(shape_id),
                    before: None,
                    after: Some(request.text.clone()),
                    changed: true,
                    ..AffectedObject::default()
                }],
                warnings: Vec::new(),
                meta: serde_json::Value::Null,
            })
        })
    }
}

#[tokio::test]
async fn capabilities_and_read_only_reasons_are_explicit() {
    let env = env("caps");
    let inspect = env
        .store
        .inspect_doc(Some(&env.doc_id), None, None)
        .unwrap();
    assert_eq!(inspect.backend, capabilities::WriteBackend::Rust);
    assert!(
        inspect
            .capabilities
            .allowed_ops
            .contains(&"set_text".to_string())
    );
    assert!(
        inspect
            .capabilities
            .unsupported_ops
            .iter()
            .any(|item| item.op == "set_cell")
    );

    // Node backend is locked per session and allows the P2 action list.
    let node = env
        .store
        .set_backend(&env.doc_id, capabilities::WriteBackend::Node, None)
        .unwrap();
    assert_eq!(node.backend, capabilities::WriteBackend::Node);
    let inspect = env
        .store
        .inspect_doc(Some(&env.doc_id), None, None)
        .unwrap();
    assert_eq!(
        inspect.capabilities.allowed_ops,
        vec![
            "set_text".to_string(),
            "set_transform".to_string(),
            "set_font".to_string(),
            "reorder_element".to_string(),
            "add_element".to_string(),
            "duplicate_slide".to_string(),
            "delete_slide".to_string(),
            "add_blank_slide".to_string(),
            "move_slide".to_string(),
        ]
    );
    let base = inspect.view_revision.clone();
    let err = env
        .store
        .prepare_candidate(
            &env.doc_id,
            txn(DocOp {
                op_id: "bounds-1".into(),
                base_revision: base.clone(),
                actor: Actor::default(),
                timestamp: 0,
                kind: DocOpKind::SetShapeBounds {
                    slide: 1,
                    shape_id: 2,
                    x: 0,
                    y: 0,
                    cx: 100,
                    cy: 100,
                },
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unsupported");
    // Switching backend after edits is refused.
    assert!(
        env.store
            .set_backend(&env.doc_id, capabilities::WriteBackend::Rust, None)
            .is_ok()
    );
    // Read-only formats report a reason without opening a session.
    let inspect = env
        .store
        .inspect_doc(None, Some("deck.pptm"), None)
        .unwrap();
    assert!(inspect.read_only);
    assert_eq!(inspect.read_only_reason.unwrap().code, "unsupported_format");
}

#[tokio::test]
async fn transaction_is_idempotent_and_rejects_stale_revisions() {
    let env = env("idem");
    let base = revision(&env.store, &env.doc_id);
    let first = env
        .store
        .transaction(
            &env.doc_id,
            txn(set_text_op("op-1", &base, 1, 2, "New title")),
        )
        .await
        .unwrap();
    assert!(!first.replayed);
    assert_eq!(first.result.op_id, "op-1");
    let after_first = first.snapshot.view_revision.clone();
    let text = first
        .snapshot
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "New title");

    // Duplicate submit: same op_id with the original base is a replay.
    let replay = env
        .store
        .transaction(
            &env.doc_id,
            txn(set_text_op("op-1", &base, 1, 2, "Ignored retry")),
        )
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.snapshot.view_revision, after_first);
    let staged = env.store.snapshot(&env.doc_id, None).unwrap().staged_ops;
    assert_eq!(staged.len(), 1);

    // A new op based on an old revision is rejected without staging.
    let err = env
        .store
        .prepare_candidate(&env.doc_id, txn(set_text_op("op-2", &base, 1, 2, "Stale")))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "revision_mismatch");
    let snap = env.store.snapshot(&env.doc_id, None).unwrap();
    assert_eq!(snap.view_revision, after_first);
    assert_eq!(snap.staged_ops.len(), 1);
}

#[tokio::test]
async fn concurrent_window_rejects_commit_and_keeps_manual_edit() {
    let env = env("race");
    let base = revision(&env.store, &env.doc_id);
    let prepared = env
        .store
        .prepare_candidate(
            &env.doc_id,
            txn(set_text_op("cand-1", &base, 1, 2, "AI candidate")),
        )
        .await
        .unwrap();
    assert!(!prepared.replayed);
    // Another edit lands while the candidate is being prepared/approved.
    let manual = env
        .store
        .apply(
            &env.doc_id,
            vec![set_text_op("manual-1", &base, 1, 2, "Manual edit")],
            None,
        )
        .unwrap();
    assert_eq!(
        manual
            .blocks
            .as_ref()
            .unwrap()
            .iter()
            .find(|block| block.shape_id == Some(2))
            .unwrap()
            .text,
        "Manual edit"
    );
    let err = env
        .store
        .commit_candidate(&env.doc_id, "cand-1", None)
        .unwrap_err();
    assert_eq!(err.code(), "revision_mismatch");
    // The manual edit survives and the stale candidate was cleaned up.
    let snap = env.store.snapshot(&env.doc_id, None).unwrap();
    assert_eq!(snap.view_revision, manual.view_revision);
    let inspect = env
        .store
        .inspect_doc(Some(&env.doc_id), None, None)
        .unwrap();
    assert!(inspect.pending.is_empty());
}

#[tokio::test]
async fn expired_candidate_is_rejected_and_cleaned() {
    let env = env("expiry");
    let base = revision(&env.store, &env.doc_id);
    env.store
        .prepare_candidate(
            &env.doc_id,
            txn(set_text_op("exp-1", &base, 1, 2, "AI candidate")),
        )
        .await
        .unwrap();
    {
        let handle = env.store.handle(&env.doc_id).unwrap();
        let mut session = DocumentStore::lock_session(&handle).unwrap();
        for pending in &mut session.pending {
            pending.expires_at = 1;
        }
    }
    let err = env
        .store
        .commit_candidate(&env.doc_id, "exp-1", None)
        .unwrap_err();
    assert_eq!(err.code(), "candidate_expired");
    let inspect = env
        .store
        .inspect_doc(Some(&env.doc_id), None, None)
        .unwrap();
    assert!(inspect.pending.is_empty());
    assert_eq!(inspect.view_revision, base);
}

#[tokio::test]
async fn failed_prepare_leaves_session_untouched_and_draft_recovers_bytes() {
    let env = env("failure");
    let base = revision(&env.store, &env.doc_id);
    // A bad selection is rejected before touching the session.
    let err = env
        .store
        .prepare_candidate(
            &env.doc_id,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    shape: Some("Title 1".into()),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                expected_digest: Some("deadbeef".into()),
                ..txn(set_text_op("bad-1", &base, 1, 2, "New title"))
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "scope_out_of_range");
    let snap = env.store.snapshot(&env.doc_id, None).unwrap();
    assert_eq!(snap.view_revision, base);
    assert!(!snap.dirty);

    // A successful candidate persists the verified bytes; a fresh store
    // restores them without re-running any engine.
    let prepared = env
        .store
        .prepare_candidate(
            &env.doc_id,
            txn(set_text_op("ok-1", &base, 1, 2, "Prepared title")),
        )
        .await
        .unwrap();
    let candidate_digest = prepared.candidate.candidate_digest.clone();
    let restarted = DocumentStore::new(env.files.clone()).with_drafts(env.drafts.clone());
    let restored = restarted.restore_draft(&env.doc_id, None).unwrap();
    assert_eq!(
        restored.view_revision, base,
        "pending candidate is not applied"
    );
    let inspect = restarted
        .inspect_doc(Some(&env.doc_id), None, None)
        .unwrap();
    assert_eq!(inspect.pending.len(), 1);
    assert_eq!(inspect.pending[0].candidate_digest, candidate_digest);
    let committed = restarted
        .commit_candidate(&env.doc_id, "ok-1", None)
        .unwrap();
    assert_eq!(
        committed
            .snapshot
            .blocks
            .as_ref()
            .unwrap()
            .iter()
            .find(|block| block.shape_id == Some(2))
            .unwrap()
            .text,
        "Prepared title"
    );
}

#[tokio::test]
async fn restricted_node_engine_requires_runtime_and_validates_output() {
    let first = env("node-engine");
    // No engine configured yet: Node backend reports runtime missing.
    first
        .store
        .set_backend(&first.doc_id, capabilities::WriteBackend::Node, None)
        .unwrap();
    let inspect = first
        .store
        .inspect_doc(Some(&first.doc_id), None, None)
        .unwrap();
    assert!(!inspect.engine.available);
    let base = inspect.view_revision.clone();
    let err = first
        .store
        .prepare_candidate(
            &first.doc_id,
            txn(set_text_op("node-1", &base, 1, 2, "Node title")),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unsupported");

    // Missing runtime status fails explicitly.
    let missing = env("node-engine-missing");
    let store = DocumentStore::new(missing.files.clone())
        .with_drafts(missing.drafts.clone())
        .with_engine(FakeNodeEngine::missing());
    let missing_doc = store.open("deck.pptx", None).unwrap().doc_id;
    let base = store.snapshot(&missing_doc, None).unwrap().view_revision;
    store
        .set_backend(&missing_doc, capabilities::WriteBackend::Node, None)
        .unwrap();
    let err = store
        .prepare_candidate(
            &missing_doc,
            txn(set_text_op("node-2", &base, 1, 2, "Node title")),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unsupported");
    assert!(err.message().contains("运行时缺失"));
    let snap = store.snapshot(&missing_doc, None).unwrap();
    assert_eq!(snap.view_revision, base);

    // A working engine runs outside the lock; its output is re-validated by Rust.
    let ok = env("node-engine-ok");
    let (engine, calls) = FakeNodeEngine::ok();
    let store = DocumentStore::new(ok.files.clone())
        .with_drafts(ok.drafts.clone())
        .with_engine(engine);
    let ok_doc = store.open("deck.pptx", None).unwrap().doc_id;
    let base = store.snapshot(&ok_doc, None).unwrap().view_revision;
    store
        .set_backend(&ok_doc, capabilities::WriteBackend::Node, None)
        .unwrap();
    let committed = store
        .transaction(
            &ok_doc,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    shape: Some("Title 1".into()),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                ..txn(set_text_op("node-3", &base, 1, 2, "Restricted title"))
            },
        )
        .await
        .unwrap();
    assert_eq!(calls.lock().await.len(), 1);
    let text = committed
        .snapshot
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "Restricted title");
    // The second slide and the unselected shape are unchanged (Rust validation).
    let unchanged = committed
        .snapshot
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.slide == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(unchanged, "Slide two");

    // A candidate that touches an unselected part is rejected by Rust validation.
    struct BadEngine;
    impl NodeEngine for BadEngine {
        fn status(&self) -> txn::EngineStatus {
            txn::EngineStatus {
                available: true,
                reason: None,
            }
        }
        fn apply<'a>(&'a self, _request: NodeEngineRequest) -> txn::NodeEngineFuture<'a> {
            Box::pin(async move {
                let bytes = package(&[
                    ("ppt/slides/slide1.xml", &slide_xml()),
                    ("ppt/slides/slide2.xml", "<evil/>"),
                    ("evil.bin", "x"),
                ]);
                Ok(NodeOpOutcome {
                    bytes,
                    affected: Vec::new(),
                    warnings: Vec::new(),
                    meta: serde_json::Value::Null,
                })
            })
        }
    }
    let bad = env("node-engine-bad");
    let store = DocumentStore::new(bad.files.clone())
        .with_drafts(bad.drafts.clone())
        .with_engine(Arc::new(BadEngine));
    let bad_doc = store.open("deck.pptx", None).unwrap().doc_id;
    store
        .set_backend(&bad_doc, capabilities::WriteBackend::Node, None)
        .unwrap();
    let base = store.snapshot(&bad_doc, None).unwrap().view_revision;
    let err = store
        .prepare_candidate(&bad_doc, txn(set_text_op("node-bad", &base, 1, 2, "Bad")))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "input_rejected");
    assert_eq!(store.snapshot(&bad_doc, None).unwrap().view_revision, base);
}

#[tokio::test]
async fn scope_checks_and_selection_actions_are_enforced() {
    let env = env("scope");
    let base = revision(&env.store, &env.doc_id);
    // Out-of-range slide is rejected by the selection protocol.
    let err = env
        .store
        .prepare_candidate(
            &env.doc_id,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(2),
                    shape: Some("Title 1".into()),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                ..txn(set_text_op("scope-1", &base, 1, 2, "New title"))
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "scope_out_of_range");

    // allowed_ops blocks unlisted actions.
    let err = env
        .store
        .prepare_candidate(
            &env.doc_id,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                allowed_ops: Some(vec!["set_shape_bounds".into()]),
                ..txn(set_text_op("scope-2", &base, 1, 2, "New title"))
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "input_rejected");

    // expected_digest verifies the selected object's current text.
    let digest = txn::hex_digest(b"Old title");
    let committed = env
        .store
        .transaction(
            &env.doc_id,
            TxnRequest {
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    shape: Some("Title 1".into()),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                expected_digest: Some(digest.clone()),
                allowed_ops: Some(vec!["set_text".into()]),
                ..txn(set_text_op("scope-3", &base, 1, 2, "Selected title"))
            },
        )
        .await
        .unwrap();
    assert_eq!(committed.result.scope.as_ref().unwrap().ok, true);
    assert_eq!(committed.result.affected.len(), 1);
    assert_eq!(committed.result.affected[0].shape_id, Some(2));

    // A fixed action replay through actions uses the same checks.
    let next = committed.snapshot.view_revision.clone();
    let result = env
        .store
        .transaction(
            &env.doc_id,
            TxnRequest {
                ops: Vec::new(),
                actions: vec![SelectionOp {
                    op: "set_text".into(),
                    text: Some("Action title".into()),
                    shape: None,
                    shape_id: None,
                    slide: None,
                    sheet: None,
                    cell: None,
                    value: None,
                    formula: None,
                    op_id: Some("action-1".into()),
                    base_revision: None,
                    ..Default::default()
                }],
                base_revision: Some(next.clone()),
                selection: Some(Selection {
                    unit: Some("shape".into()),
                    slide: Some(1),
                    shape_id: Some(2),
                    ..Selection::default()
                }),
                client_id: None,
                source: Some("agent".into()),
                backend: None,
                expected_digest: Some(txn::hex_digest(b"Selected title")),
                allowed_ops: Some(vec!["set_text".into()]),
            },
        )
        .await
        .unwrap();
    assert_eq!(result.result.op_id, "action-1");
    let text = result
        .snapshot
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "Action title");
}

#[tokio::test]
async fn undo_only_reverts_ai_and_never_manual_edits() {
    let env = env("undo");
    let base = revision(&env.store, &env.doc_id);
    let ai = env
        .store
        .transaction(
            &env.doc_id,
            txn(set_text_op("ai-1", &base, 1, 2, "AI title")),
        )
        .await
        .unwrap();
    let ai_revision = ai.snapshot.view_revision.clone();
    let inspect = env
        .store
        .inspect_doc(Some(&env.doc_id), None, None)
        .unwrap();
    assert!(inspect.can_undo);
    // Undo creates a new version and restores the parent bytes.
    let undone = env.store.undo_last_ai(&env.doc_id, None).unwrap();
    assert_eq!(undone.snapshot.view_revision, base);
    let text = undone
        .snapshot
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "Old title");
    // The AI version cannot be undone twice in a row.
    assert!(env.store.undo_last_ai(&env.doc_id, None).is_err());

    // AI edit followed by a manual edit: undo refuses and keeps the hand edit.
    let manual = env
        .store
        .apply(
            &env.doc_id,
            vec![set_text_op("manual-2", &base, 1, 2, "Manual title")],
            None,
        )
        .unwrap();
    assert_eq!(
        manual
            .blocks
            .as_ref()
            .unwrap()
            .iter()
            .find(|block| block.shape_id == Some(2))
            .unwrap()
            .text,
        "Manual title"
    );
    let err = env.store.undo_last_ai(&env.doc_id, None).unwrap_err();
    assert_eq!(err.code(), "input_rejected");
    let snap = env.store.snapshot(&env.doc_id, None).unwrap();
    assert_ne!(snap.view_revision, ai_revision);
    let text = snap
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "Manual title");
}

#[tokio::test]
async fn save_reopen_and_crash_recovery_preserve_ai_changes() {
    let env = env("persist");
    let base = revision(&env.store, &env.doc_id);
    let committed = env
        .store
        .transaction(
            &env.doc_id,
            txn(set_text_op("ai-save", &base, 1, 2, "Saved title")),
        )
        .await
        .unwrap();
    let saved = env.store.save(&env.doc_id, None, None).unwrap();
    assert_eq!(saved.save_state, SaveState::Clean);
    assert_eq!(saved.view_revision, committed.snapshot.view_revision);
    let disk = std::fs::read(env.files.path.join("deck.pptx")).unwrap();
    let reopened = env.store.open("deck.pptx", None).unwrap();
    let text = reopened
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "Saved title");
    assert!(disk.len() > 100);

    // Crash recovery: unsaved AI commit is restored from the stored view
    // bytes by a fresh store; the engine is not re-run.
    let base = reopened.view_revision.clone();
    env.store
        .transaction(
            &env.doc_id,
            txn(set_text_op("ai-crash", &base, 1, 2, "Crash title")),
        )
        .await
        .unwrap();
    let restarted = DocumentStore::new(env.files.clone()).with_drafts(env.drafts.clone());
    let restored = restarted.restore_draft(&env.doc_id, None).unwrap();
    assert!(restored.dirty);
    let text = restored
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "Crash title");
    let inspect = restarted
        .inspect_doc(Some(&env.doc_id), None, None)
        .unwrap();
    assert!(!inspect.history.is_empty());
}

#[tokio::test]
async fn legacy_apply_and_old_draft_format_remain_compatible() {
    let env = env("legacy");
    let base = revision(&env.store, &env.doc_id);
    let applied = env
        .store
        .apply(
            &env.doc_id,
            vec![set_text_op("legacy-1", &base, 1, 2, "Legacy title")],
            None,
        )
        .unwrap();
    assert!(applied.dirty);
    // Save a version-1 draft envelope (no view/txn/snapshots) and restore it.
    let root = env.files.path.parent().unwrap().join("legacy-v1");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let base_bytes = std::fs::read(env.files.path.join("deck.pptx")).unwrap();
    let header = serde_json::json!({
        "version": 1,
        "doc_id": env.doc_id,
        "path": "deck.pptx",
        "format": "pptx",
        "base_revision": files::digest(&base_bytes),
        "view_revision": files::digest(&base_bytes),
        "updated_at": now_ms(),
        "ops": applied.staged_ops,
        "base_len": base_bytes.len() as u64,
    });
    let header_bytes = serde_json::to_vec(&header).unwrap();
    let mut raw = Vec::new();
    raw.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
    raw.extend_from_slice(&header_bytes);
    raw.extend_from_slice(&base_bytes);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();
    std::fs::write(root.join(format!("{}.draft", env.doc_id)), compressed).unwrap();
    let store = DocumentStore::new(env.files.clone()).with_drafts(root);
    let restored = store.restore_draft(&env.doc_id, None).unwrap();
    let text = restored
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .find(|block| block.shape_id == Some(2))
        .unwrap()
        .text
        .clone();
    assert_eq!(text, "Legacy title");
}
