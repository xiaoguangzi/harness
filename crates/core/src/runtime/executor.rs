//! Typed I/O handles for the model's short IDs. Lifecycle and replay always
//! use the manager ticket. Executor handles retain output and stop signals,
//! never resource queues or a second admission policy.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub const AGENT_LIMIT: usize = 8;
const PROCESS_LIMIT: usize = 8;
pub(crate) const SCRIPT_LIMIT: usize = 16;
const KEEP_OUTPUTS: usize = 16;

pub(crate) trait TaskExecutor: Send + Sync {
    fn id(&self) -> &str;
    fn running(&self) -> bool;
}

pub(crate) struct Registry<T> {
    next: AtomicU64,
    handles: Mutex<Vec<Arc<T>>>,
}

impl<T> Default for Registry<T> {
    fn default() -> Self {
        Self {
            next: AtomicU64::new(1),
            handles: Mutex::default(),
        }
    }
}

impl<T: TaskExecutor> Registry<T> {
    pub fn resume_after(&self, seq: u64) {
        self.next
            .fetch_max(seq.saturating_add(1), Ordering::Relaxed);
    }

    pub fn next_id(&self, prefix: &str) -> String {
        format!("{prefix}_{}", self.next.fetch_add(1, Ordering::Relaxed))
    }

    pub fn register(&self, handle: Arc<T>) {
        let mut handles = self.handles.lock().unwrap();
        handles.push(handle);
        let mut finished = handles.iter().filter(|t| !t.running()).count();
        handles.retain(|t| {
            if finished <= KEEP_OUTPUTS || t.running() {
                return true;
            }
            finished -= 1;
            false
        });
    }

    pub fn all(&self) -> Vec<Arc<T>> {
        self.handles.lock().unwrap().clone()
    }
    pub fn running(&self) -> Vec<Arc<T>> {
        self.all().into_iter().filter(|t| t.running()).collect()
    }
    pub fn clear(&self) {
        self.handles.lock().unwrap().clear();
    }
    pub fn clear_finished(&self) -> usize {
        let mut handles = self.handles.lock().unwrap();
        let before = handles.len();
        handles.retain(|h| h.running());
        before - handles.len()
    }

    pub fn get(&self, id: &str, label: &str) -> Result<Arc<T>, String> {
        let handles = self.handles.lock().unwrap();
        handles
            .iter()
            .find(|t| t.id() == id.trim())
            .cloned()
            .ok_or_else(|| {
                let ids = handles.iter().map(|t| t.id()).collect::<Vec<_>>();
                if ids.is_empty() {
                    format!("No {label} {id}; none was started")
                } else {
                    format!("No {label} {id} (there are {})", ids.join(", "))
                }
            })
    }
}

pub(crate) struct Executors {
    pub processes: Registry<crate::tools::shells::Shell>,
    pub mcp: Registry<crate::extensions::mcp::Task>,
    background: Arc<Semaphore>,
    agents: Arc<Semaphore>,
}

impl Default for Executors {
    fn default() -> Self {
        Self {
            processes: Registry::default(),
            mcp: Registry::default(),
            background: Arc::new(Semaphore::new(PROCESS_LIMIT)),
            agents: Arc::new(Semaphore::new(AGENT_LIMIT)),
        }
    }
}

impl Executors {
    pub(super) fn claim_recovered(&self) -> Option<OwnedSemaphorePermit> {
        self.background.clone().try_acquire_owned().ok()
    }

    pub fn try_process(&self) -> Result<OwnedSemaphorePermit, String> {
        self.background.clone().try_acquire_owned().map_err(|_| {
            super::capacity_refused();
            format!("{PROCESS_LIMIT} background commands are already running; stop one with kill_shell first")
        })
    }

    pub async fn reserve_process(&self) -> OwnedSemaphorePermit {
        self.background
            .clone()
            .acquire_owned()
            .await
            .expect("runtime quota is never closed")
    }

    pub fn try_agent(&self) -> anyhow::Result<OwnedSemaphorePermit> {
        self.agents.clone().try_acquire_owned().map_err(|_| {
            super::capacity_refused();
            anyhow::anyhow!("{AGENT_LIMIT} subagents are already running; wait for one to finish or stop one first")
        })
    }
}
