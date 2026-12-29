//! A bounded recent list survives a renderer refresh. Lagging listeners re-fetch it.
//! File events are coalesced per path in a 400ms stability window before broadcast.
use crate::{
    documents::DocumentNotice,
    files::Files,
};
use anyhow::Result;
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

pub const WATCH_DEBOUNCE_MS: u64 = 400;

#[derive(Clone, Serialize, Debug)]
pub struct Change {
    pub path: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

impl Change {
    pub fn document(notice: &DocumentNotice) -> Self {
        let kind = match notice.kind.as_str() {
            "document_conflict" => "document_conflict",
            _ => "document_changed",
        };
        Self {
            path: notice.path.clone(),
            kind,
            doc_id: Some(notice.doc_id.clone()),
            view_revision: Some(notice.view_revision.clone()),
            disk_revision: Some(notice.disk_revision.clone()),
            origin: Some(notice.origin.clone()),
        }
    }
}

struct Raw {
    path: String,
    is_create: bool,
}

struct Pending {
    deadline: Instant,
    created_only: bool,
}

pub struct Watch {
    _watcher: RecommendedWatcher,
    recent: Arc<Mutex<VecDeque<Change>>>,
    pub events: broadcast::Sender<Change>,
}

impl Watch {
    pub fn start(files: Arc<Files>) -> Result<Self> {
        let recent = Arc::new(Mutex::new(VecDeque::<Change>::new()));
        let (events, _) = broadcast::channel(256);
        let (history, tx, root, filter_root) = (
            recent.clone(),
            events.clone(),
            files.path.clone(),
            files.clone(),
        );
        let (raw_tx, raw_rx) = mpsc::channel::<Raw>();
        let worker_root = root.clone();
        let worker_tx = tx.clone();
        std::thread::Builder::new()
            .name("harness-watch-debounce".into())
            .spawn(move || {
                let debounce = Duration::from_millis(WATCH_DEBOUNCE_MS);
                let mut pending: HashMap<String, Pending> = HashMap::new();
                loop {
                    let now = Instant::now();
                    let next = pending.values().map(|p| p.deadline).min();
                    let raw = match next {
                        Some(deadline) => {
                            let wait = deadline.saturating_duration_since(now);
                            match raw_rx.recv_timeout(wait) {
                                Ok(raw) => raw,
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    // Emit all paths whose stability window elapsed.
                                    let now = Instant::now();
                                    let ready: Vec<(String, Pending)> = pending
                                        .iter()
                                        .filter(|(_, p)| p.deadline <= now)
                                        .map(|(path, _)| path.clone())
                                        .collect::<Vec<_>>()
                                        .into_iter()
                                        .filter_map(|path| pending.remove(&path).map(|p| (path, p)))
                                        .collect();
                                    for (path, p) in ready {
                                        emit(&worker_root, &history, &worker_tx, path, p);
                                    }
                                    continue;
                                }
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        None => match raw_rx.recv() {
                            Ok(raw) => raw,
                            Err(_) => break,
                        },
                    };
                    let entry = pending.entry(raw.path).or_insert(Pending {
                        deadline: Instant::now() + debounce,
                        created_only: raw.is_create,
                    });
                    entry.deadline = Instant::now() + debounce;
                    entry.created_only = entry.created_only && raw.is_create;
                }
            })
            .ok();
        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else {
                    let _ = tx.send(Change {
                        path: String::new(),
                        kind: "reset",
                        doc_id: None,
                        view_revision: None,
                        disk_revision: None,
                        origin: None,
                    });
                    return;
                };
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                let is_create = event.kind.is_create();
                for path in event.paths {
                    let Some(relative) = filter_root.relative(&path) else {
                        continue;
                    };
                    if relative
                        .split('/')
                        .any(|p| matches!(p, "node_modules" | "target" | ".venv"))
                    {
                        continue;
                    }
                    let _ = raw_tx.send(Raw {
                        path: relative,
                        is_create,
                    });
                }
            },
            Config::default().with_follow_symlinks(false),
        )?;
        watcher.watch(&root, RecursiveMode::Recursive)?;
        Ok(Self {
            _watcher: watcher,
            recent,
            events,
        })
    }

    pub fn recent(&self) -> Vec<Change> {
        self.recent.lock().unwrap().iter().cloned().collect()
    }
}

fn emit(
    root: &PathBuf,
    history: &Arc<Mutex<VecDeque<Change>>>,
    tx: &broadcast::Sender<Change>,
    path: String,
    pending: Pending,
) {
    let full = root.join(&path);
    let kind = if !full.exists() {
        "file_deleted"
    } else if pending.created_only {
        "file_created"
    } else {
        "file_changed"
    };
    let change = Change {
        path,
        kind,
        doc_id: None,
        view_revision: None,
        disk_revision: None,
        origin: None,
    };
    if let Ok(mut list) = history.lock() {
        list.retain(|e| e.path != change.path);
        list.push_front(change.clone());
        list.truncate(100);
    }
    let _ = tx.send(change);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn coalesces_rapid_writes_per_path_and_ignores_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let files = Arc::new(Files::open(dir.path()).unwrap());
        let watch = Watch::start(files).unwrap();
        let mut rx = watch.events.subscribe();
        let target = dir.path().join("note.txt");
        for i in 0..5 {
            std::fs::write(&target, format!("v{i}")).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        // A temp save file must be ignored even though it shares the folder.
        std::fs::write(dir.path().join(".harness-save-1-2"), "tmp").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let first = loop {
            match rx.try_recv() {
                Ok(change) => break change,
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
                    if Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("no event: {error:?}"),
            }
        };
        assert_eq!(first.path, "note.txt");
        assert!(matches!(first.kind, "file_changed" | "file_created"));
        // Stability window should have coalesced the burst into a single event.
        std::thread::sleep(Duration::from_millis(700));
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn document_change_carries_contract_fields() {
        let notice = DocumentNotice {
            kind: "document_conflict".into(),
            doc_id: "d1".into(),
            path: "a.txt".into(),
            view_revision: "v".into(),
            disk_revision: "d".into(),
            origin: "external".into(),
        };
        let change = Change::document(&notice);
        assert_eq!(change.kind, "document_conflict");
        assert_eq!(change.doc_id.as_deref(), Some("d1"));
        assert_eq!(change.origin.as_deref(), Some("external"));
    }
}
