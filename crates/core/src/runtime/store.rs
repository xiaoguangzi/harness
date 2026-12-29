//! A store receives immutable transitions in session order. The writer
//! acknowledges a barrier only after the event, materialized view and any
//! private lease metadata have committed in the same transaction.
use super::supervisor::ProcessRecord;
use super::{Metrics, TaskEvent, TaskView};
use anyhow::Result;
use std::collections::HashMap;
use std::fs::File;
use std::sync::Arc;

pub struct StoredSession {
    pub lease: File,
    pub processes: HashMap<String, ProcessRecord>,
    pub seq: u64,
    pub tasks: Vec<TaskView>,
    pub events: Vec<Arc<TaskEvent>>,
    pub metrics: Metrics,
    pub last_shell: u64,
    pub last_mcp: u64,
}

pub struct Transition {
    /// Keep the advisory lock through the final queued transaction.
    pub lease: Option<Arc<File>>,
    pub event: Arc<TaskEvent>,
    pub metrics: Option<Box<Metrics>>,
    pub process: Option<Box<ProcessRecord>>,
}

#[async_trait::async_trait]
pub trait TaskStore: Send + Sync {
    fn unfinished(&self) -> Result<Vec<String>>;
    /// None indicates that another process holds the session lease.
    fn load(&self, session: &str) -> Result<Option<StoredSession>>;
    /// The result is part of conversation history only. It must never
    /// be included in replayable task events or the metrics projection.
    fn record_result(
        &self,
        session: &str,
        child: Option<usize>,
        position: usize,
        result: &serde_json::Value,
    ) -> Result<()>;
    fn append(&self, record: Transition);
    fn metrics(&self, session: &str, metrics: Metrics);
    /// Persisted worktree leases. Backends without durable leases keep the
    /// ownership files and session checkouts as before.
    fn worktrees(&self) -> Result<Vec<serde_json::Value>> {
        Ok(Vec::new())
    }
    fn save_worktree(&self, _lease: &serde_json::Value) -> Result<()> {
        Ok(())
    }
    fn remove_worktree(&self, _id: &str) -> Result<()> {
        Ok(())
    }
    async fn flush(&self) -> Result<()>;
}
