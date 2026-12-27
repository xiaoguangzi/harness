//! A bounded recent list survives a renderer refresh. Lagging listeners re-fetch it.
use crate::files::Files;
use anyhow::Result;
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::broadcast;

#[derive(Clone, Serialize)]
pub struct Change {
    pub path: String,
    pub kind: &'static str,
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
        let (history, tx, root) = (recent.clone(), events.clone(), files.path.clone());
        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else {
                    let _ = tx.send(Change {
                        path: String::new(),
                        kind: "reset",
                    });
                    return;
                };
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                for path in event.paths {
                    let Some(relative) = files.relative(&path) else {
                        continue;
                    };
                    if relative
                        .split('/')
                        .any(|p| matches!(p, "node_modules" | "target" | ".venv"))
                    {
                        continue;
                    }
                    let kind = if !path.exists() {
                        "file_deleted"
                    } else if event.kind.is_create() {
                        "file_created"
                    } else {
                        "file_changed"
                    };
                    let change = Change {
                        path: relative,
                        kind,
                    };
                    let mut list = history.lock().unwrap();
                    list.retain(|e| e.path != change.path);
                    list.push_front(change.clone());
                    list.truncate(100);
                    let _ = tx.send(change);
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
