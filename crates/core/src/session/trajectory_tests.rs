//! File-backend trajectory sidecar tests.

use super::*;
use std::os::unix::fs::MetadataExt;

fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    (dir, store)
}

fn events() -> Vec<Value> {
    vec![
        json!({"type": "user", "text": "hi"}),
        json!({"type": "tool_call", "id": "t1", "name": "bash", "input": {"command": "ls"}}),
        // Future observer fields (timestamps, durations, per-request usage) are
        // free-form and must survive a round trip unchanged.
        json!({"type": "usage", "at": 1700000000, "duration_ms": 42, "usage": {"input": 3, "output": 5}}),
        json!({"type": "thinking", "text": "…"}),
    ]
}

#[test]
fn trajectory_round_trips_beside_the_session_file() {
    let (dir, store) = temp_store();
    store.save_trajectory("abc", &events()).unwrap();
    assert_eq!(store.load_trajectory("abc").unwrap(), events());
    assert_eq!(store.load_trajectory("a").unwrap(), events());
    let sidecar = dir.path().join("abc.trajectory.jsonl");
    assert!(sidecar.is_file());
    assert_eq!(std::fs::metadata(&sidecar).unwrap().mode() & 0o777, 0o600);
    let text = std::fs::read_to_string(&sidecar).unwrap();
    assert_eq!(text.lines().count(), events().len());
    store
        .save_trajectory("abc", &[events()[0].clone()])
        .unwrap();
    assert_eq!(store.load_trajectory("abc").unwrap().len(), 1);
}

#[test]
fn trajectory_missing_reads_empty_and_empty_clears() {
    let (_dir, store) = temp_store();
    assert!(store.load_trajectory("nope").unwrap().is_empty());
    store.save_trajectory("abc", &events()).unwrap();
    store.clear_trajectory("abc").unwrap();
    assert!(store.load_trajectory("abc").unwrap().is_empty());
}

#[test]
fn trajectory_append_extends_saved_events() {
    let (_dir, store) = temp_store();
    store.save_trajectory("abc", &events()[..2]).unwrap();
    store.append_trajectory("abc", &events()[2..]).unwrap();
    assert_eq!(store.load_trajectory("abc").unwrap(), events());
}

#[test]
fn trajectory_skips_malformed_lines() {
    let (dir, store) = temp_store();
    let sidecar = dir.path().join("abc.trajectory.jsonl");
    std::fs::write(
        &sidecar,
        format!(
            "{}\nnot json\n\n{}\n{{\"type\":\"cut\"\n",
            events()[0],
            events()[1]
        ),
    )
    .unwrap();
    assert_eq!(
        store.load_trajectory("abc").unwrap(),
        events()[..2].to_vec()
    );
}

#[test]
fn trajectory_is_removed_with_the_session() {
    let (dir, store) = temp_store();
    let meta = fork_meta(
        &Meta {
            id: "src".into(),
            archived: false,
            cwd: ".".into(),
            title: "t".into(),
            model: "m".into(),
            system: None,
            tools: None,
            effort: None,
            tool_mode: None,
            browser_mode: None,
            project_id: None,
            orchestrator: false,
            parent_session_id: None,
            interrupted: false,
            received: Vec::new(),
            created: 1,
            updated: 1,
            messages: 0,
            elapsed: 0,
            worktree: None,
        },
        dir.path().display().to_string(),
        0,
    );
    store
        .save(
            &meta,
            &[Message::user(vec![json!({"type": "text", "text": "hi"})])],
        )
        .unwrap();
    store.save_trajectory(&meta.id, &events()).unwrap();
    assert!(
        dir.path()
            .join(format!("{}.trajectory.jsonl", meta.id))
            .is_file()
    );
    store.remove(&meta.id).unwrap();
    assert!(
        !dir.path()
            .join(format!("{}.trajectory.jsonl", meta.id))
            .exists()
    );
    assert!(store.load_trajectory(&meta.id).unwrap().is_empty());

    // clear() removes the trajectory sidecar with the session too.
    store
        .save(
            &meta,
            &[Message::user(vec![json!({"type": "text", "text": "hi"})])],
        )
        .unwrap();
    store.save_trajectory(&meta.id, &events()).unwrap();
    store.clear(&meta.id).unwrap();
    assert!(
        !dir.path()
            .join(format!("{}.trajectory.jsonl", meta.id))
            .exists()
    );
}
