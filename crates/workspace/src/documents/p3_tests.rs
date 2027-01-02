use super::*;
use std::os::unix::fs::PermissionsExt;

fn workspace() -> (tempfile::TempDir, Arc<Files>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "hello").unwrap();
    let files = Arc::new(Files::open(dir.path()).unwrap());
    let home = tempfile::tempdir().unwrap();
    (dir, files, home)
}

fn text_op(op_id: &str, base: &str, text: &str) -> DocOp {
    DocOp {
        op_id: op_id.into(),
        base_revision: base.into(),
        actor: Actor::default(),
        timestamp: 0,
        kind: DocOpKind::ReplaceText { text: text.into() },
    }
}

#[test]
fn apply_batch_is_atomic_and_mixed_replay_validates() {
    let (_dir, files, home) = workspace();
    let drafts = home.path().join("drafts");
    let ops = home.path().join("ops");
    let store = DocumentStore::new(files.clone())
        .with_drafts(drafts.clone())
        .with_oplog(ops.clone());
    let opened = store.open("note.txt", None).unwrap();

    // Second op fails validation -> nothing from the batch is staged/persisted.
    let err = store
        .apply(
            &opened.doc_id,
            vec![
                text_op("o1", &opened.view_revision, "first"),
                text_op("o2", "stale-base", "second"),
            ],
            None,
        )
        .unwrap_err();
    assert_eq!(err.code(), "revision_mismatch");
    let snap = store.snapshot(&opened.doc_id, None).unwrap();
    assert_eq!(snap.view_revision, opened.view_revision);
    assert_eq!(snap.text.as_deref(), Some("hello"));
    assert!(!snap.dirty);
    assert!(snap.staged_ops.is_empty());
    assert!(!drafts.join(format!("{}.draft", opened.doc_id)).exists());
    assert!(store.oplog.as_ref().unwrap().load(&opened.doc_id).is_none());

    // A kind/format failure later in the batch also rolls back the prefix.
    let err = store
        .apply(
            &opened.doc_id,
            vec![
                text_op("o3", &opened.view_revision, "ok"),
                DocOp {
                    op_id: "o4".into(),
                    base_revision: String::new(),
                    actor: Actor::default(),
                    timestamp: 0,
                    kind: DocOpKind::ReplaceOfficeBlocks {
                        edits: vec![OfficeEdit {
                            id: 0,
                            text: "x".into(),
                        }],
                    },
                },
            ],
            None,
        )
        .unwrap_err();
    assert_eq!(err.code(), "invalid_input");
    let snap = store.snapshot(&opened.doc_id, None).unwrap();
    assert!(!snap.dirty);
    assert!(snap.staged_ops.is_empty());
    assert_eq!(snap.view_revision, opened.view_revision);

    // Valid two-op batch: second op chains via the actual intermediate revision.
    let mid = files::digest(b"one");
    let batch = store
        .apply(
            &opened.doc_id,
            vec![
                text_op("o1", &opened.view_revision, "one"),
                text_op("o2", &mid, "two"),
            ],
            None,
        )
        .unwrap();
    assert_eq!(batch.staged_ops.len(), 2);
    assert_eq!(batch.text.as_deref(), Some("two"));
    assert_eq!(batch.view_revision, files::digest(b"two"));

    // Mixed replay + new op with stale base fails atomically.
    let err = store
        .apply(
            &opened.doc_id,
            vec![
                text_op("o1", "ignored", "x"),
                text_op("o3", "stale", "three"),
            ],
            None,
        )
        .unwrap_err();
    assert_eq!(err.code(), "revision_mismatch");
    let snap = store.snapshot(&opened.doc_id, None).unwrap();
    assert_eq!(snap.staged_ops.len(), 2);
    assert_eq!(snap.view_revision, batch.view_revision);
    assert_eq!(snap.text.as_deref(), Some("two"));

    // Replaying only seen ops succeeds regardless of stale base revisions.
    let replay = store
        .apply(
            &opened.doc_id,
            vec![
                text_op("o1", "stale", "ignored"),
                text_op("o2", "also-stale", "ignored"),
            ],
            None,
        )
        .unwrap();
    assert_eq!(replay.view_revision, batch.view_revision);
    assert_eq!(replay.staged_ops.len(), 2);
    assert_eq!(replay.text.as_deref(), Some("two"));

    // Mixed seen + new op: duplicate skipped, new empty-base op chains from current view.
    let mixed = store
        .apply(
            &opened.doc_id,
            vec![
                text_op("o1", "stale", "ignored"),
                text_op("o3", "", "three"),
            ],
            None,
        )
        .unwrap();
    assert_eq!(mixed.staged_ops.len(), 3);
    assert_eq!(mixed.staged_ops[2].op_id, "o3");
    assert_eq!(mixed.staged_ops[2].base_revision, batch.view_revision);
    assert_eq!(mixed.text.as_deref(), Some("three"));
    let log = store.oplog.as_ref().unwrap().load(&opened.doc_id).unwrap();
    let ids: Vec<&str> = log.iter().map(|r| r.op_id.as_str()).collect();
    assert_eq!(ids, vec!["o1", "o2", "o3"]);
    assert!(log.iter().all(|r| !r.saved));
}

#[test]
fn oplog_persists_across_restart_cross_save_and_reload() {
    let (dir, files, home) = workspace();
    let drafts = home.path().join("drafts");
    let ops = home.path().join("ops");
    let store = DocumentStore::new(files.clone())
        .with_drafts(drafts.clone())
        .with_oplog(ops.clone());
    let opened = store.open("note.txt", None).unwrap();
    let actor = Actor::Agent {
        task: Some(9),
        turn: Some("turn-2".into()),
    };
    let applied = store
        .apply(
            &opened.doc_id,
            vec![DocOp {
                op_id: "cross-1".into(),
                base_revision: opened.view_revision.clone(),
                actor: actor.clone(),
                timestamp: 0,
                kind: DocOpKind::ReplaceText { text: "v1".into() },
            }],
            None,
        )
        .unwrap();
    let saved = store.save(&opened.doc_id, None, None).unwrap();
    assert_eq!(saved.disk_revision, files::digest(b"v1"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "v1"
    );
    let log_file = ops.join(format!("{}.json", opened.doc_id));
    assert_eq!(
        std::fs::metadata(&log_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let log = store.oplog.as_ref().unwrap().load(&opened.doc_id).unwrap();
    assert_eq!(log.len(), 1);
    assert!(log[0].saved);
    assert_eq!(log[0].actor, actor);
    assert_eq!(log[0].base_revision, opened.view_revision);
    assert!(log[0].timestamp > 0);
    assert!(log[0].summary.len() < 500);

    // Restart: saved op history restores seen_ops and keeps cross-save replay idempotent.
    let restarted = DocumentStore::new(files.clone())
        .with_drafts(drafts.clone())
        .with_oplog(ops.clone());
    let reopened = restarted.open("note.txt", None).unwrap();
    assert_eq!(reopened.text.as_deref(), Some("v1"));
    assert_eq!(reopened.view_revision, saved.disk_revision);
    let replay = restarted
        .apply(
            &opened.doc_id,
            vec![text_op("cross-1", "stale-base", "ignored")],
            None,
        )
        .unwrap();
    assert_eq!(replay.view_revision, saved.disk_revision);
    assert!(replay.staged_ops.is_empty());
    assert!(!replay.dirty);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "v1"
    );
    assert_eq!(applied.view_revision, saved.view_revision);

    // New staged op persists as unsaved; reload drops it but keeps saved history.
    let staged = restarted
        .apply(
            &opened.doc_id,
            vec![text_op("cross-2", &reopened.view_revision, "v2")],
            None,
        )
        .unwrap();
    assert_eq!(staged.staged_ops.len(), 1);
    let log = restarted
        .oplog
        .as_ref()
        .unwrap()
        .load(&opened.doc_id)
        .unwrap();
    assert_eq!(log.len(), 2);
    assert!(log[0].saved);
    assert!(!log[1].saved);
    let reloaded = restarted.reload(&opened.doc_id, None).unwrap();
    assert_eq!(reloaded.text.as_deref(), Some("v1"));
    let log = restarted
        .oplog
        .as_ref()
        .unwrap()
        .load(&opened.doc_id)
        .unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].op_id, "cross-1");
    assert!(log[0].saved);
    // The dropped op id can be staged anew after reload.
    let restaged = restarted
        .apply(
            &opened.doc_id,
            vec![text_op("cross-2", &reloaded.view_revision, "v2-reloaded")],
            None,
        )
        .unwrap();
    assert_eq!(restaged.text.as_deref(), Some("v2-reloaded"));

    // Discard clears both draft and persistent op history.
    restarted.discard(&opened.doc_id, None).unwrap();
    assert!(!log_file.exists());
    assert!(!drafts.join(format!("{}.draft", opened.doc_id)).exists());
}

#[test]
fn editor_tracking_handles_more_than_fifty_files() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..60 {
        std::fs::write(dir.path().join(format!("f{i:02}.txt")), format!("orig-{i}")).unwrap();
    }
    let files = Arc::new(Files::open(dir.path()).unwrap());
    let store = DocumentStore::new(files);
    for i in 0..60 {
        let path = format!("f{i:02}.txt");
        let opened = store.open(&path, None).unwrap();
        let applied = store
            .apply(
                &opened.doc_id,
                vec![text_op(
                    &format!("op-{i}"),
                    &opened.view_revision,
                    &format!("new-{i}"),
                )],
                None,
            )
            .unwrap();
        assert!(applied.dirty);
        store.save(&opened.doc_id, None, None).unwrap();
    }
    let changes = store.editor_changes();
    assert_eq!(changes.len(), 60);
    for i in 0..60 {
        let path = format!("f{i:02}.txt");
        assert!(changes.contains(&path), "missing {path}");
        assert_eq!(
            store.editor_original(&path),
            Some(format!("orig-{i}").into_bytes()),
            "{path}"
        );
    }
}

#[test]
fn cross_process_lease_files_are_shared_expire_and_recover_from_corruption() {
    let (_dir, files, home) = workspace();
    let leases_root = home.path().join("leases");
    let a_store = DocumentStore::new(files.clone()).with_leases(leases_root.clone());
    let b_store = DocumentStore::new(files.clone()).with_leases(leases_root.clone());
    let a = a_store.open("note.txt", Some("a")).unwrap();
    assert_eq!(a.owner.as_ref().unwrap().client_id, "a");
    assert!(!a.read_only);
    let lease_file = leases_root.join(format!("{}.json", a.doc_id));
    assert_eq!(
        std::fs::metadata(&lease_file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Second store/process sees the lease as read-only and cannot steal via acquire.
    let b = b_store.open("note.txt", Some("b")).unwrap();
    assert_eq!(b.owner.as_ref().unwrap().client_id, "a");
    assert!(b.read_only);
    let err = b_store
        .lease(&a.doc_id, "b", LeaseAction::Acquire)
        .unwrap_err();
    assert_eq!(err.code(), "lease_conflict");
    let err = b_store
        .apply(
            &a.doc_id,
            vec![text_op("b-op", &b.view_revision, "nope")],
            Some("b"),
        )
        .unwrap_err();
    assert_eq!(err.code(), "lease_conflict");

    // Takeover is visible to the other process immediately.
    let taken = b_store
        .lease(&a.doc_id, "b", LeaseAction::Takeover)
        .unwrap();
    assert_eq!(taken.owner.as_ref().unwrap().client_id, "b");
    let a_again = a_store.open("note.txt", Some("a")).unwrap();
    assert!(a_again.read_only);
    assert_eq!(a_again.owner.as_ref().unwrap().client_id, "b");
    let err = a_store
        .apply(
            &a.doc_id,
            vec![text_op("a-op", &a_again.view_revision, "nope")],
            Some("a"),
        )
        .unwrap_err();
    assert_eq!(err.code(), "lease_conflict");

    // Expired lease file is ignored and can be acquired (overwritten).
    let lease_store = leases::LeaseStore::new(leases_root.clone());
    lease_store
        .write(
            &a.doc_id,
            &OwnerLease {
                client_id: "b".into(),
                expires_at: 0,
            },
        )
        .unwrap();
    let acquired = a_store.lease(&a.doc_id, "a", LeaseAction::Acquire).unwrap();
    assert_eq!(acquired.owner.as_ref().unwrap().client_id, "a");
    assert!(!acquired.read_only);

    // Corrupt lease file is ignored and overwritten on open/acquire.
    std::fs::write(&lease_file, b"{not json").unwrap();
    let b_recovered = b_store.open("note.txt", Some("b")).unwrap();
    assert_eq!(b_recovered.owner.as_ref().unwrap().client_id, "b");
    assert!(!b_recovered.read_only);
    let read_back = lease_store.read(&a.doc_id, now_ms()).unwrap();
    assert_eq!(read_back.client_id, "b");

    // Release removes the shared file so the other process can acquire again.
    b_store.lease(&a.doc_id, "b", LeaseAction::Release).unwrap();
    assert!(!lease_file.exists());
    let reacquired = a_store.lease(&a.doc_id, "a", LeaseAction::Acquire).unwrap();
    assert_eq!(reacquired.owner.as_ref().unwrap().client_id, "a");
    assert_eq!(
        lease_store.read(&a.doc_id, now_ms()).unwrap().client_id,
        "a"
    );
}

#[test]
fn lease_file_io_failure_degrades_without_blocking_editing_or_saving() {
    let (dir, files, home) = workspace();
    let bad_root = home.path().join("leases-is-a-file");
    std::fs::write(&bad_root, "not a directory").unwrap();
    let store = DocumentStore::new(files).with_leases(bad_root);
    let opened = store.open("note.txt", Some("a")).unwrap();
    assert_eq!(opened.owner.as_ref().unwrap().client_id, "a");
    let applied = store
        .apply(
            &opened.doc_id,
            vec![text_op("io-op", &opened.view_revision, "still works")],
            Some("a"),
        )
        .unwrap();
    assert!(applied.dirty);
    let saved = store.save(&opened.doc_id, Some("a"), None).unwrap();
    assert!(!saved.dirty);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "still works"
    );
    // Lease enforcement degrades when its files cannot be read/written; edits
    // and saves must still work instead of failing on lease I/O.
    let degraded = store
        .lease(&opened.doc_id, "b", LeaseAction::Acquire)
        .unwrap();
    assert_eq!(degraded.owner.as_ref().unwrap().client_id, "b");
}
