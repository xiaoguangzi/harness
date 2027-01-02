//! The subagents of one conversation. Each is a conversation of its own that
//! outlives its runs, the parent's turns and the app: it is saved with the
//! parent's, and a message continues it with its context.
//!
//! A run ends in one report, which goes to the parent's inbox. A call that
//! waits for it takes it out from there ([`Subagents::collect`]); otherwise
//! the parent's next request takes it along, or a turn starts for it. So the
//! model gets each report once, whether it waited, was interrupted while it
//! did, or the app quit in between.
//!
//! Delivering a message ([`Subagents::send`]) and waiting for a report
//! ([`Subagents::wait`]) are separate: a message to a running subagent joins
//! its inbox (`Delivery::Steer` asks it to yield at a safe boundary,
//! `Delivery::Queue` waits for a natural turn boundary), while one to an idle
//! subagent starts a new run. Waiting ends without ending the run when the
//! parent gets new input. `collect` adds the tool-call semantics: foreground
//! while waiting, and stopped if the waiting turn is cancelled.
//!
//! Interrupting the turn stops the runs a call waits for; the others go on.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::AbortHandle;

use super::worktree::{Isolation, Worktree};
use super::{ForkBase, MAX_RESULT_BYTES, Reporter};
use crate::agent::{Agent, Inbox, Observer, RoundSnapshot, UsageLog};
use crate::extensions::hooks::Hooks;
use crate::llm::{Client, Message};
use crate::runtime::{Delivery, Runtime};
use crate::session::checkpoint::FileHistory;
use crate::session::{Autosave, TranscriptWrite};
use crate::tools::{ToolOutput, spill, truncate};

/// Subagents of one conversation that may run at once.
pub const MAX_RUNNING: usize = crate::runtime::executor::AGENT_LIMIT;
/// Subagents kept in memory; the oldest saved ones that rest are loaded
/// again when they are continued.
const MAX_LIVE: usize = 16;
/// How often a running subagent's conversation is saved, at most.
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// Reports are cut to this many bytes in progress events.
const MAX_EVENT_REPORT_BYTES: usize = 20_000;
/// Tool outputs are cut to this many characters in the detail transcript.
const MAX_TRANSCRIPT_BYTES: usize = 20_000;
/// What a stopped subagent said last is cut to this many bytes.
const MAX_LAST_SAID_BYTES: usize = 4_000;

tokio::task_local! {
    static CONTEXT: (Arc<Subagents>, Client, bool);
}

/// Runs `future`, a turn of the conversation that owns `subagents`, so the
/// subagent tools it calls act on that conversation and new subagents start
/// from its current `client`. `nested` says the conversation is a
/// subagent's, which starts none.
pub async fn scope<F: Future>(
    subagents: Arc<Subagents>,
    client: Client,
    nested: bool,
    future: F,
) -> F::Output {
    CONTEXT.scope((subagents, client, nested), future).await
}

/// The subagents and model of the conversation whose turn is running.
pub fn current() -> Option<(Arc<Subagents>, Client)> {
    CONTEXT
        .try_with(|(subagents, client, _)| (subagents.clone(), client.clone()))
        .ok()
}

/// Whether the running turn is a subagent's.
pub fn nested() -> bool {
    CONTEXT.try_with(|(_, _, nested)| *nested).unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    Running,
    Completed,
    Failed,
    Stopped,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Stopped => "stopped",
        }
    }
}

pub struct Subagents {
    /// The parent's token counts, which the subagents add to.
    usage: Arc<UsageLog>,
    /// The parent's checkpoints, where the files the subagents change are
    /// kept.
    history: Arc<FileHistory>,
    /// The parent's hooks, which each subagent runs as its own.
    hooks: Mutex<Hooks>,
    /// In the order they started.
    children: Mutex<Vec<Arc<Child>>>,
    shared: Arc<Shared>,
    /// What a fork starts from, while the calls that may start one run.
    fork_base: Mutex<Option<ForkBase>>,
}

/// What the subagents of a conversation have in common.
struct Shared {
    manager: Arc<crate::runtime::TaskManager>,
    /// The parent's inbox, where reports go.
    parent: Arc<Inbox>,
    /// Where progress goes.
    reporter: Mutex<Option<Reporter>>,
    /// Where the parent's conversation is saved, if it is.
    store: Mutex<Option<Autosave>>,
}

impl Shared {
    fn report(&self, event: &Value) {
        let reporter = self.reporter.lock().unwrap().clone();
        if let Some(reporter) = reporter {
            reporter(event);
        }
    }
}

pub struct Child {
    /// Its place among the saved subagents.
    position: usize,
    pub id: String,
    pub agent_type: String,
    /// The tool call that started this subagent (the agent tool call id), for
    /// restoring the nesting in trajectories and span trees.
    pub parent_tool_call_id: Option<String>,
    color: Option<String>,
    pub description: String,
    pub model: String,
    effort: String,
    /// The tools it has: continued later, it gets no others.
    tools: Vec<String>,
    /// Whether no call waits for the run.
    background: AtomicBool,
    tool_calls: AtomicUsize,
    /// What the run's latest tool call was, e.g. `bash: cargo test`.
    last_call: Mutex<Option<String>>,
    /// Its prompts, replies and tool calls, in order, for the detail view.
    transcript: Mutex<Transcript>,
    state: Mutex<State>,
    changed: Notify,
    saving: Mutex<Saving>,
    shared: Arc<Shared>,
}

struct State {
    status: Status,
    /// Counts runs, so a stopped run cannot overwrite a later one.
    run: u64,
    started: Instant,
    updated_at: u64,
    /// How long the last run took, once it ended.
    took: Option<Duration>,
    handle: Option<AbortHandle>,
    execution: Option<(crate::runtime::Ticket, tokio::sync::OwnedSemaphorePermit)>,
    /// The last run's report, once it ended.
    output: Option<ToolOutput>,
    /// `None` for one that was saved and not continued since.
    live: Option<Arc<Live>>,
    /// The worktree of one that is not live, as saved.
    worktree: Option<Value>,
}

/// The range an incremental subagent save will write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SavePlan {
    from: usize,
    total: usize,
    generation: u64,
    epoch: u64,
    full: bool,
}

impl Saving {
    fn plan(&self, total: usize, epoch: u64) -> SavePlan {
        // Recompute the range from a stable prefix; anything uncertain
        // falls back to a full save.
        let full = self.needs_full
            || self.saved_prefix == 0
            || epoch != self.epoch
            || total < self.saved_prefix;
        let generation = match full {
            true => self.generation.saturating_add(1).max(1),
            false => self.generation,
        };
        let from = match full {
            true => 0,
            false => self
                .dirty_from
                .min(self.saved_prefix.saturating_sub(1))
                .min(total),
        };
        SavePlan {
            from,
            total,
            generation,
            epoch,
            full,
        }
    }

    /// Advances the saved state only after the database commit succeeded.
    fn committed(&mut self, plan: &SavePlan) {
        self.saved_prefix = plan.total;
        self.saved_total = plan.total;
        self.dirty_from = plan.total.saturating_sub(1);
        self.generation = plan.generation;
        self.epoch = plan.epoch;
        self.needs_full = false;
    }

    /// A failed or not-saved attempt leaves the trusted prefix untouched and
    /// forces the next attempt to rebuild from a full snapshot.
    fn failed(&mut self) {
        self.needs_full = true;
        self.dirty_from = 0;
    }
}

/// A subagent's transcript and the marks its next save needs: which entries
/// were added or changed since the last commit. Marking entries where they are
/// written avoids comparing a second copy of the whole transcript.
#[derive(Default)]
struct Transcript {
    entries: Vec<Value>,
    /// Entries added or changed since the last committed save, each stamped
    /// with the mutation that touched it. A save that commits clears only the
    /// stamps it carried, so an entry touched while it was in flight stays
    /// marked.
    dirty: BTreeMap<usize, u64>,
    /// The stamp of the latest mutation.
    stamp: u64,
    /// The store holds these entries, so a save may write only the changes.
    committed: bool,
    /// The generation of the last committed save.
    generation: u64,
    /// The whole transcript must be written next: a save failed, or nothing
    /// was committed yet.
    needs_full: bool,
}

impl Transcript {
    /// Marks a transcript already stored as it is, e.g. one loaded from a
    /// saved subagent.
    fn saved(entries: Vec<Value>) -> Self {
        Self {
            entries,
            committed: true,
            ..Self::default()
        }
    }

    /// Appends an entry, marked as new.
    fn push(&mut self, entry: Value) {
        let index = self.entries.len();
        self.entries.push(entry);
        self.touch(index);
    }

    /// Marks entry `index` as changed since the last commit.
    fn touch(&mut self, index: usize) {
        self.stamp += 1;
        self.dirty.insert(index, self.stamp);
    }

    /// What to write now, and the stamp the commit covers. `whole` asks for
    /// every entry, for a backend that keeps the transcript in its record.
    fn changes(&self, whole: bool) -> (TranscriptWrite, u64) {
        let full = whole || self.needs_full || !self.committed;
        let generation = match full {
            true => self.generation.saturating_add(1),
            false => self.generation,
        };
        let entries = match full {
            true => self
                .entries
                .iter()
                .enumerate()
                .map(|(index, entry)| (index, entry.clone()))
                .collect(),
            false => self
                .dirty
                .keys()
                .map(|index| (*index, self.entries[*index].clone()))
                .collect(),
        };
        let write = TranscriptWrite {
            len: self.entries.len(),
            entries,
            full,
            generation,
        };
        (write, self.stamp)
    }

    /// Takes the commit of `write`, which carried every mark up to `stamp`.
    fn committed(&mut self, write: &TranscriptWrite, stamp: u64) {
        self.dirty.retain(|_, mark| *mark > stamp);
        self.committed = true;
        self.generation = write.generation;
        self.needs_full = false;
    }

    /// A failed save leaves every mark and rewrites everything next time.
    fn failed(&mut self) {
        self.needs_full = true;
    }
}

/// A subagent in memory.
struct Live {
    agent: tokio::sync::Mutex<Agent>,
    /// The child's own inbox: messages sent to it while it runs.
    inbox: Arc<Inbox>,
    runtime: Arc<Runtime>,
    /// The worktree context of the conversation that started it, for a
    /// subagent without a worktree of its own (a conversation working in
    /// one).
    isolation: Option<Isolation>,
    workdir: Option<std::path::PathBuf>,
    /// The git worktree it works in, with `isolation: "worktree"`. Kept
    /// last so the agent's background commands stop before it is removed.
    worktree: Option<Worktree>,
    /// Prospective-writer signal held while the subagent is live.
    _intent: Option<crate::tools::scheduling::WriteIntent>,
}

/// Persists the subagent's worktree lease with its session/task identity so
/// a restart can verify and report it.
fn record_worktree(runtime: &crate::runtime::Runtime, id: &str, tree: &Worktree, status: &str) {
    let identity = runtime.identity();
    let Some(session) = identity.session.as_deref().filter(|s| !s.is_empty()) else {
        return;
    };
    let task = identity.task.map(|task| task.to_string());
    let lease = tree.lease(
        session,
        task.as_deref(),
        &format!("subagent {id}"),
        status,
        None,
    );
    let _ = runtime.manager().save_worktree(&lease);
}

/// How much of a subagent is saved as it is now.
#[derive(Default)]
struct Saving {
    record: bool,
    /// Whether the saved record says the model has the report.
    reported: bool,
    messages: bool,
    /// The conversation it belongs to was left; it must not end up in the
    /// next one.
    forgotten: bool,
    /// Stable persisted prefix of the full conversation (archived + active).
    saved_prefix: usize,
    /// Earliest message position that may differ from what is persisted.
    dirty_from: usize,
    /// Message count after the last successful commit.
    saved_total: usize,
    /// Distinguishes rewrites (compact, rewind, reset) from ordinary appends.
    generation: u64,
    /// Agent history epoch at the last successful commit.
    epoch: u64,
    /// A failed save or an unknown prefix requires a full rewrite next.
    needs_full: bool,
}

/// A frozen conversation snapshot handed to [`Child::save`] at the end of a
/// run and when a loaded subagent is synced with its parent.
struct OwnedSnapshot {
    messages: Vec<Message>,
    epoch: u64,
}

impl crate::agent::RoundSnapshot for OwnedSnapshot {
    fn conversation(&self) -> Vec<Message> {
        self.messages.clone()
    }

    fn round_len(&self) -> usize {
        self.messages.len()
    }

    fn round_tail(&self, from: usize) -> Vec<Message> {
        self.messages[from.min(self.messages.len())..].to_vec()
    }

    fn round_epoch(&self) -> u64 {
        self.epoch
    }
}

/// A run of a subagent.
#[derive(Clone)]
pub struct Run {
    pub child: Arc<Child>,
    run: u64,
}

/// What delivering a message to a subagent did.
pub enum Sent {
    /// The subagent was running: the message waits in its inbox and is read
    /// at its next safe boundary (`Delivery::Steer`) or natural turn
    /// boundary (`Delivery::Queue`).
    Joined { run: Run, progress: String },
    /// The subagent was not running: a new run started with the message.
    Started(Run),
}

impl Sent {
    pub fn run(&self) -> Run {
        match self {
            Sent::Joined { run, .. } | Sent::Started(run) => run.clone(),
        }
    }
}

/// How a wait for a subagent's report ended.
pub enum WaitOutcome {
    /// The run ended and this wait took its report out of the parent's inbox.
    Report(ToolOutput),
    /// The run ended, but its report already went to another call or message.
    Claimed,
    /// New input for the parent ended the wait; the run goes on in the
    /// background and its report arrives in a later message.
    Detached { progress: String },
}

impl Run {
    pub(crate) fn running(&self) -> bool {
        let state = self.child.state.lock().unwrap();
        state.run == self.run && state.status == Status::Running
    }

    pub(crate) async fn finished(&self) {
        loop {
            let changed = self.child.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self.running() {
                return;
            }
            changed.await;
        }
    }

    fn key(&self) -> String {
        self.child.key(self.run)
    }

    /// How the run stands, for `wait_tasks`: the report itself is in the
    /// parent's inbox, which its next request takes along.
    pub(crate) fn standing(&self) -> Value {
        let pending = self.child.shared.parent.holds(&self.key());
        let state = self.child.state.lock().unwrap();
        let mut standing = json!({"task_id": self.child.id, "status": state.status.as_str()});
        if state.status == Status::Running {
            standing["progress"] = json!(self.child.progress(&state));
        } else {
            standing["report"] = json!(if pending {
                "follows"
            } else {
                "you already have it"
            });
        }
        standing
    }
}

/// What it takes to continue a subagent that is not in memory.
pub struct Saved {
    pub agent_type: String,
    pub model: String,
    pub effort: String,
    pub tools: Vec<String>,
    pub worktree: Option<Value>,
    pub messages: Vec<Message>,
}

impl Subagents {
    pub fn new(
        parent: Arc<Inbox>,
        usage: Arc<UsageLog>,
        history: Arc<FileHistory>,
        hooks: Hooks,
    ) -> Self {
        Self {
            usage,
            history,
            hooks: Mutex::new(hooks),
            children: Mutex::new(Vec::new()),
            shared: Arc::new(Shared {
                manager: parent
                    .manager()
                    .unwrap_or_else(crate::runtime::TaskManager::new),
                parent,
                reporter: Mutex::new(None),
                store: Mutex::new(None),
            }),
            fork_base: Mutex::new(None),
        }
    }

    /// Saves the subagents with the conversation `store` saves.
    pub fn set_store(&self, store: Option<Autosave>) {
        *self.shared.store.lock().unwrap() = store;
    }

    /// Takes up the subagents saved with a resumed conversation. The model
    /// hears with its next request of reports it did not get, and of runs
    /// that were cut off.
    pub fn resume(&self) -> Result<()> {
        let Some(store) = self.shared.store.lock().unwrap().clone() else {
            return Ok(());
        };
        let children: Vec<Arc<Child>> = store
            .subagents()?
            .into_iter()
            .enumerate()
            .map(|(index, record)| Arc::new(Child::saved(record, index, self.shared.clone())))
            .collect();
        *self.children.lock().unwrap() = children;
        self.sync();
        Ok(())
    }

    /// Saves what changed since it was last saved, e.g. that the model now
    /// has a report. Called whenever the parent's conversation was saved.
    pub fn sync(&self) {
        let children = self.children.lock().unwrap().clone();
        for child in children {
            child.sync();
        }
    }

    /// Keeps what a fork would start from (`None` forgets it).
    pub fn set_fork_base(&self, base: Option<ForkBase>) {
        *self.fork_base.lock().unwrap() = base;
    }

    pub fn fork_base(&self) -> Option<ForkBase> {
        self.fork_base.lock().unwrap().clone()
    }

    /// Gives subagents started from here on `hooks` (as theirs).
    pub fn set_hooks(&self, hooks: Hooks) {
        *self.hooks.lock().unwrap() = hooks;
    }

    /// Sends this conversation's subagent progress to `reporter` instead of
    /// the `agent` tool's.
    pub fn set_reporter(&self, reporter: Reporter) {
        *self.shared.reporter.lock().unwrap() = Some(reporter);
    }

    /// Starts `agent` on `prompt` as a new subagent. Progress goes to
    /// `fallback` if the conversation set no place for it.
    pub fn spawn(
        &self,
        agent: Agent,
        agent_type: &str,
        description: &str,
        prompt: String,
        worktree: Option<Worktree>,
        intent: Option<crate::tools::scheduling::WriteIntent>,
        fallback: &Reporter,
    ) -> Result<Run> {
        self.shared
            .reporter
            .lock()
            .unwrap()
            .get_or_insert_with(|| fallback.clone());
        let mut children = self.children.lock().unwrap();
        let slot = self.shared.manager.executors.try_agent()?;
        let id = new_id(&children, agent_type);
        let child = Arc::new(Child {
            position: children.iter().map(|c| c.position + 1).max().unwrap_or(0),
            agent_type: agent_type.to_string(),
            parent_tool_call_id: crate::runtime::call_id(),
            color: agent.color.clone(),
            description: description.to_string(),
            model: agent.model().to_string(),
            effort: agent.client().effort().as_str().to_string(),
            tools: agent.tools().names().map(String::from).collect(),
            background: AtomicBool::new(true),
            tool_calls: AtomicUsize::new(0),
            last_call: Mutex::new(None),
            transcript: Mutex::new(Transcript::default()),
            state: Mutex::new(State {
                status: Status::Stopped,
                run: 0,
                started: Instant::now(),
                updated_at: crate::session::now(),
                took: None,
                handle: None,
                execution: None,
                output: None,
                live: Some(self.adopt(agent, &id, agent_type, worktree, intent)),
                worktree: None,
            }),
            id,
            changed: Notify::new(),
            saving: Mutex::default(),
            shared: self.shared.clone(),
        });
        children.push(child.clone());
        // Started under the lock, so a message sent meanwhile cannot start it too.
        let run = child.start(prompt, slot)?;
        let resting = rest(&children);
        drop(children);
        drop(resting);
        child.save(None);
        Ok(run)
    }

    /// Makes `agent` subagent `id` of this conversation.
    fn adopt(
        &self,
        mut agent: Agent,
        id: &str,
        agent_type: &str,
        worktree: Option<Worktree>,
        intent: Option<crate::tools::scheduling::WriteIntent>,
    ) -> Arc<Live> {
        agent.set_usage(self.usage.clone());
        agent.set_file_history(self.history.clone());
        agent.set_hooks(self.hooks.lock().unwrap().for_subagent(id, agent_type));
        // Resource waits and conflicts name the session, parent task and
        // subagent that holds or asks for them.
        let parent = crate::runtime::current();
        let parent_identity = parent
            .as_ref()
            .map(|runtime| runtime.identity())
            .unwrap_or_default();
        let session = agent.hooks().session_id();
        let runtime = agent.runtime().clone();
        runtime.manager().attach(&self.shared.manager);
        runtime.set_identity(crate::runtime::Identity {
            session: (!session.is_empty())
                .then_some(session)
                .or(parent_identity.session),
            task: parent_identity.task,
            agent: Some(id.to_string()),
            agent_type: Some(agent_type.to_string()),
        });
        // A subagent's call phases, waits and processes reach the parent
        // task's runtime events as soon as they change, not on the next poll.
        if let Some(parent) = parent {
            let parent = Arc::downgrade(&parent);
            runtime.on_change(move || {
                if let Some(parent) = parent.upgrade() {
                    parent.changed();
                }
            });
        }
        if let Some(tree) = &worktree {
            record_worktree(&runtime, id, tree, "active");
        }
        Arc::new(Live {
            inbox: agent.inbox().clone(),
            runtime,
            isolation: super::worktree::current_isolation(),
            workdir: crate::tools::workdir::current(),
            worktree,
            _intent: intent,
            agent: tokio::sync::Mutex::new(agent),
        })
    }

    /// Whether subagent `id` is an `agent_type` that is not in memory.
    pub fn is_unloaded(&self, id: &str, agent_type: &str) -> bool {
        self.find(id).is_ok_and(|child| {
            child.agent_type == agent_type && child.state.lock().unwrap().live.is_none()
        })
    }

    /// What it takes to continue subagent `id` if it is not in memory.
    pub fn to_load(&self, id: &str) -> Result<Option<Saved>> {
        let child = self.find(id)?;
        let worktree = {
            let state = child.state.lock().unwrap();
            if state.live.is_some() {
                return Ok(None);
            }
            state.worktree.clone()
        };
        let store = self.shared.store.lock().unwrap().clone();
        let messages =
            store.map_or_else(|| Ok(Vec::new()), |s| s.subagent_messages(child.position))?;
        if messages.is_empty() {
            bail!("the conversation of subagent {id} was not saved; start a new one for more work");
        }
        Ok(Some(Saved {
            agent_type: child.agent_type.clone(),
            model: child.model.clone(),
            effort: child.effort.clone(),
            tools: child.tools.clone(),
            worktree,
            messages,
        }))
    }

    /// Sends `message` to subagent `id` without waiting for its report: one
    /// that runs reads it from its inbox at its next safe boundary
    /// (`Delivery::Steer`) or natural turn boundary (`Delivery::Queue`); one
    /// that is not running starts a new run on it, as `loaded` if it was not
    /// in memory.
    pub fn send(
        &self,
        id: &str,
        message: String,
        mode: Delivery,
        loaded: Option<(Agent, Option<Worktree>)>,
    ) -> Result<Sent> {
        // Runs start under this lock only.
        let children = self.children.lock().unwrap();
        let child = find(&children, id)?;
        {
            let state = child.state.lock().unwrap();
            if state.status == Status::Running {
                let Some(live) = &state.live else {
                    bail!("subagent {id} is running but not loaded; try again in a moment");
                };
                child.log(json!({"type": "user", "text": message.as_str()}));
                // The run takes this lock to finish, so it still reads this.
                let text = format!("A message from the agent that started you:\n\n{message}");
                live.inbox
                    .send_message(vec![json!({"type": "text", "text": text})], None, mode);
                let run = Run {
                    run: state.run,
                    child: child.clone(),
                };
                let progress = child.progress(&state);
                if let Some((_, Some(tree))) = loaded {
                    tree.leave();
                }
                return Ok(Sent::Joined { run, progress });
            }
        }
        let slot = self.shared.manager.executors.try_agent()?;
        if let Some((agent, worktree)) = loaded {
            let mut state = child.state.lock().unwrap();
            if state.live.is_none() {
                state.live = Some(self.adopt(agent, id, &child.agent_type, worktree, None));
            } else if let Some(tree) = worktree {
                tree.leave();
            }
        }
        let run = child.start(message, slot)?;
        let resting = rest(&children);
        drop(children);
        drop(resting);
        child.save(None);
        Ok(Sent::Started(run))
    }

    /// Waits for `run` to end, without marking it foreground or stopping it
    /// if the wait is dropped. A message from the user ends the wait, not
    /// the run.
    pub async fn wait(&self, run: &Run) -> WaitOutcome {
        let child = &run.child;
        let _waiting = crate::runtime::waiting(vec![child.id.clone()]);
        let finished = tokio::select! {
            biased;
            () = run.finished() => true,
            () = self.shared.parent.input_wanted() => false,
        };
        if !finished {
            let state = child.state.lock().unwrap();
            return WaitOutcome::Detached {
                progress: child.progress(&state),
            };
        }
        let first = self.shared.parent.acknowledge(&run.key());
        let state = child.state.lock().unwrap();
        let output = state
            .output
            .clone()
            .filter(|_| first && state.run == run.run);
        match output {
            Some(output) => WaitOutcome::Report(ToolOutput {
                content: format!(
                    "{}\n\n(agent_id: {} · {})",
                    output.content,
                    child.id,
                    child.progress(&state)
                ),
                ..output
            }),
            None => WaitOutcome::Claimed,
        }
    }

    /// Waits for the report of `run` and takes it out of the parent's
    /// inbox. The run counts as foreground while it waits; a message from
    /// the user ends the wait, not the run, and dropping the wait (the
    /// parent's turn was stopped) stops the run.
    pub async fn collect(&self, run: &Run) -> ToolOutput {
        struct StopOnDrop<'a>(Option<&'a Run>);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                if let Some(run) = self.0 {
                    run.child.stop(
                        Some(run.run),
                        Some(("The user interrupted the turn that waited for it", false)),
                    );
                }
            }
        }
        let child = &run.child;
        child.background.store(false, Ordering::Relaxed);
        let mut stop = StopOnDrop(Some(run));
        let outcome = self.wait(run).await;
        stop.0 = None;
        match outcome {
            WaitOutcome::Report(output) => output,
            WaitOutcome::Claimed => ToolOutput::ok(format!(
                "Subagent {} finished; its report went to another call or message.",
                child.id
            )),
            WaitOutcome::Detached { progress } => {
                child.background.store(true, Ordering::Relaxed);
                ToolOutput::ok(format!(
                    "Subagent {} goes on in the background ({progress}), as a message from the user came in. Its \
                     report arrives in a later message.",
                    child.id
                ))
            }
        }
    }

    /// Stops subagent `id` if it is running; it can be continued. With
    /// `tell`, as when the user stopped it, the parent hears of it, and
    /// starts a turn for it if `tell` says so. False if it was not running.
    pub fn stop(&self, id: &str, tell: Option<bool>) -> Result<bool> {
        let note = tell.map(|wake| ("The user stopped it", wake));
        Ok(self.find(id)?.stop(None, note))
    }

    /// How subagent `id` stands, for the model that stopped it.
    pub fn standing(&self, id: &str) -> Result<String> {
        let child = self.find(id)?;
        let (mut text, live) = {
            let state = child.state.lock().unwrap();
            (child.progress(&state), state.live.clone())
        };
        if let Some(tree) = live.as_ref().and_then(|live| live.worktree.as_ref()) {
            text.push_str(&format!(". {}", tree.whereabouts()));
        }
        if let Some(said) = child.last_said() {
            text.push_str(&format!("\n\nIt said last:\n{said}"));
        }
        Ok(text)
    }

    /// Stops every running subagent, as the user asked; returns how many.
    pub fn stop_all(&self) -> usize {
        let children = self.children.lock().unwrap().clone();
        let note = Some(("The user stopped it", false));
        children.iter().filter(|c| c.stop(None, note)).count()
    }

    /// Stops and forgets every subagent, e.g. for a new conversation. What
    /// is saved of them stays with the conversation they belong to.
    pub fn reset(&self) {
        let children = std::mem::take(&mut *self.children.lock().unwrap());
        for child in children {
            child.stop(None, Some(("The conversation was closed", false)));
            child.saving.lock().unwrap().forgotten = true;
        }
    }

    /// How many subagents run that no call waits for.
    pub fn running_in_background(&self) -> usize {
        let children = self.children.lock().unwrap();
        children
            .iter()
            .filter(|c| c.is_running() && c.background.load(Ordering::Relaxed))
            .count()
    }

    /// The runs under way.
    pub(crate) fn running(&self) -> Vec<Run> {
        let children = self.children.lock().unwrap().clone();
        let runs = children.into_iter().map(Child::latest);
        runs.filter(Run::running).collect()
    }

    /// The latest run of subagent `id`.
    pub(crate) fn latest(&self, id: &str) -> Result<Run> {
        Ok(self.find(id)?.latest())
    }

    /// The live runtime state (calls, waits, processes, MCP tasks) of each
    /// subagent that is running or still has live work, for the parent task's
    /// runtime snapshot and events.
    pub fn runtime_snapshots(&self) -> Vec<Value> {
        let children = self.children.lock().unwrap().clone();
        let mut snapshots = Vec::new();
        for child in children {
            let (live, running) = {
                let state = child.state.lock().unwrap();
                (state.live.clone(), state.status == Status::Running)
            };
            let Some(live) = live else { continue };
            let snapshot = live.runtime.snapshot();
            let empty = ["calls", "processes", "tasks"].iter().all(|key| {
                snapshot
                    .get(*key)
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
            });
            if !running && empty {
                continue;
            }
            let wait = live.runtime.wait();
            snapshots.push(json!({
                "id": child.id,
                "agent_type": child.agent_type,
                "status": if running { "running" } else { "stopped" },
                "runtime": snapshot,
                "wait": wait,
            }));
        }
        snapshots
    }

    /// Each subagent's current state, oldest first. Polled, so without the
    /// transcripts, which can hold images.
    pub fn list(&self) -> Vec<Value> {
        let children = self.children.lock().unwrap().clone();
        let mut list = Vec::new();
        for child in children {
            let mut item = child.snapshot();
            if let Some(said) = child.last_said() {
                let line = said.lines().next().unwrap_or_default();
                item["preview"] = json!(line.chars().take(160).collect::<String>());
            }
            list.push(item);
        }
        list
    }

    /// Every subagent with its transcript.
    pub fn export(&self) -> Vec<Value> {
        let children = self.children.lock().unwrap().clone();
        children.iter().map(|child| child.detail()).collect()
    }

    /// Subagent `id`'s current state and transcript, for the detail view.
    pub fn detail(&self, id: &str) -> Result<Value> {
        Ok(self.find(id)?.detail())
    }

    fn find(&self, id: &str) -> Result<Arc<Child>> {
        find(&self.children.lock().unwrap(), id)
    }
}

impl Drop for Subagents {
    fn drop(&mut self) {
        self.reset();
    }
}

fn find(children: &[Arc<Child>], id: &str) -> Result<Arc<Child>> {
    if let Some(child) = children.iter().find(|c| c.id == id) {
        return Ok(child.clone());
    }
    let ids: Vec<&str> = children
        .iter()
        .rev()
        .take(12)
        .map(|c| c.id.as_str())
        .collect();
    match ids.is_empty() {
        true => bail!("no subagent `{id}`: this conversation has started none"),
        false => bail!(
            "no subagent `{id}` in this conversation; the latest are {}",
            ids.join(", ")
        ),
    }
}

/// `explore-2`: a name the model and the user can tell from the others, not
/// taken by any of `children`, saved ones included.
fn new_id(children: &[Arc<Child>], agent_type: &str) -> String {
    let name: String = agent_type
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let mut n = 1 + children
        .iter()
        .filter(|c| c.agent_type == agent_type)
        .count();
    while children.iter().any(|c| c.id == format!("{name}-{n}")) {
        n += 1;
    }
    format!("{name}-{n}")
}

/// Takes the oldest subagents beyond [`MAX_LIVE`] that rest out of memory.
/// To be dropped without the lock on `children`: that may run git.
fn rest(children: &[Arc<Child>]) -> Vec<Arc<Live>> {
    let is_live = |c: &&Arc<Child>| c.state.lock().unwrap().live.is_some();
    let over = children
        .iter()
        .filter(is_live)
        .count()
        .saturating_sub(MAX_LIVE);
    children
        .iter()
        .filter_map(|c| c.rest())
        .take(over)
        .collect()
}

impl Child {
    /// A subagent from its saved `record`. One that was running was cut off.
    fn saved(record: Value, index: usize, shared: Arc<Shared>) -> Self {
        let text = |key: &str| record[key].as_str().unwrap_or_default().to_string();
        let number = |key: &str| record[key].as_u64().unwrap_or(0);
        let cut_off = record["status"] == "running";
        let status = match record["status"].as_str() {
            Some("completed") => Status::Completed,
            Some("failed") => Status::Failed,
            _ => Status::Stopped,
        };
        // A record without a transcript was not saved with one, so the first
        // save writes every entry instead of assuming what is stored.
        let transcript = match record["transcript"].as_array() {
            Some(entries) => Transcript::saved(entries.clone()),
            None => Transcript::default(),
        };
        let child = Self {
            position: record["position"].as_u64().map_or(index, |p| p as usize),
            id: text("id"),
            agent_type: text("agent_type"),
            parent_tool_call_id: record["parent_tool_call_id"].as_str().map(String::from),
            color: record["color"].as_str().map(String::from),
            description: text("description"),
            model: text("model"),
            effort: text("effort"),
            tools: record["tools"]
                .as_array()
                .map(|names| {
                    names
                        .iter()
                        .filter_map(|n| n.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            background: AtomicBool::new(record["background"] == true),
            tool_calls: AtomicUsize::new(number("tool_calls") as usize),
            last_call: Mutex::new(record["last_call"].as_str().map(String::from)),
            transcript: Mutex::new(transcript),
            changed: Notify::new(),
            saving: Mutex::new(Saving {
                record: !cut_off,
                // Earlier versions did not say; the model had those reports.
                reported: record["reported"] != false,
                messages: true,
                forgotten: false,
                ..Saving::default()
            }),
            shared,
            state: Mutex::new(State {
                status,
                run: number("run"),
                started: Instant::now(),
                updated_at: number("updated_at"),
                took: Some(Duration::from_secs(number("seconds"))),
                handle: None,
                execution: None,
                output: record["report"].as_str().map(|report| ToolOutput {
                    is_error: status != Status::Completed,
                    ..ToolOutput::ok(report)
                }),
                live: None,
                worktree: record.get("worktree").filter(|w| w.is_object()).cloned(),
            }),
        };
        if cut_off {
            child.log(json!({"type": "note", "text": "已停止"}));
        }
        if record["reported"] == false {
            let mut state = child.state.lock().unwrap();
            if cut_off {
                state.output = Some(child.stopped("The app was closed"));
            }
            let key = child.key(state.run);
            child
                .shared
                .parent
                .push_report(key, child.notification(&state), false);
        }
        child
    }

    fn key(&self, run: u64) -> String {
        format!("agent:{}:{run}", self.id)
    }

    fn latest(self: Arc<Self>) -> Run {
        let run = self.state.lock().unwrap().run;
        Run { child: self, run }
    }

    fn is_running(&self) -> bool {
        self.state.lock().unwrap().status == Status::Running
    }

    fn label(&self) -> String {
        format!("{}: {}", self.agent_type, self.description)
    }

    fn log(&self, entry: Value) {
        self.transcript.lock().unwrap().push(entry);
    }

    /// Lets go of what a saved subagent that rests holds in memory.
    fn rest(&self) -> Option<Arc<Live>> {
        {
            let saving = self.saving.lock().unwrap();
            if !saving.record || !saving.messages {
                return None;
            }
        }
        let mut state = self.state.lock().unwrap();
        if state.status == Status::Running {
            return None;
        }
        let live = state.live.take()?;
        if live
            .runtime
            .shells
            .list()
            .iter()
            .any(|(_, _, running)| *running)
        {
            state.live = Some(live);
            return None;
        }
        state.worktree = live.worktree.as_ref().map(Worktree::checkout);
        Some(live)
    }

    /// Starts a run on `prompt`. Only one start may go on at a time.
    fn start(
        self: &Arc<Self>,
        prompt: String,
        slot: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<Run> {
        let run = {
            let mut state = self.state.lock().unwrap();
            state.run += 1;
            state.status = Status::Running;
            state.started = Instant::now();
            state.updated_at = crate::session::now();
            state.took = None;
            state.output = None;
            state.run
        };
        self.background.store(true, Ordering::Relaxed);
        self.tool_calls.store(0, Ordering::Relaxed);
        *self.last_call.lock().unwrap() = None;
        self.log(json!({"type": "user", "text": prompt.as_str()}));
        self.report(None);
        let mut state = self.state.lock().unwrap();
        let live = state.live.clone().context("the subagent is not loaded")?;
        let weak = Arc::downgrade(self);
        let ticket = self.shared.manager.subagent(&self.id, move || {
            if let Some(child) = weak.upgrade() {
                child.stop(
                    Some(run),
                    Some(("The user cancelled this subagent run", true)),
                );
            }
        });
        live.runtime.manager().set_parent(&ticket);
        state.execution = Some((ticket, slot));
        let task = self.clone().run(live, run, prompt);
        // The run takes this lock to finish, so it cannot end before its
        // handle is stored.
        state.handle = Some(tokio::spawn(task).abort_handle());
        drop(state);
        self.changed.notify_waiters();
        Ok(Run {
            child: self.clone(),
            run,
        })
    }

    async fn run(self: Arc<Self>, live: Arc<Live>, run: u64, prompt: String) {
        live.runtime.changed();
        let mut content = vec![json!({"type": "text", "text": prompt})];
        loop {
            let mut agent = live.agent.lock().await;
            agent.set_on_round(self.position, self.saver());
            // A stopped run leaves the history to repair before counting it.
            agent.finish_cancelled().await;
            let start = agent.conversation_len();
            let mut observer = SubObserver {
                child: &self,
                text: String::new(),
                scripts: Default::default(),
            };
            // Removed after a run that left nothing in it.
            if let Some(tree) = &live.worktree
                && let Err(e) = tree.ensure()
            {
                content = vec![
                    json!({"type": "text", "text": format!("Your git worktree could not be made again ({e:#}); stop and report that.")}),
                ];
            }
            let turn = Box::pin(agent.run_turn(std::mem::take(&mut content), &mut observer));
            let result = if let Some(tree) = &live.worktree {
                super::worktree::scope(tree, turn).await
            } else if let Some(isolation) = &live.isolation {
                let workdir = live.workdir.clone();
                let workdir = workdir.unwrap_or_else(crate::tools::workdir::get);
                super::worktree::scope_isolated(isolation.clone(), workdir, turn).await
            } else if let Some(workdir) = &live.workdir {
                crate::tools::workdir::scope(Some(workdir.clone()), turn).await
            } else {
                turn.await
            };
            observer.flush_text();
            let ok = result.is_ok();
            let mut output = outcome(
                &agent,
                start,
                result,
                self.tool_calls.load(Ordering::Relaxed),
            );
            let messages = agent.conversation();
            let epoch = agent.round_epoch();
            drop(agent);
            let superseded = |state: &State| state.run != run || state.status != Status::Running;
            if superseded(&self.state.lock().unwrap()) {
                return;
            }
            if ok {
                live.runtime
                    .manager()
                    .wait_for_background(&live.inbox)
                    .await;
            }
            if !(ok && live.inbox.wants_turn())
                && let Some(tree) = &live.worktree
            {
                let busy = live
                    .runtime
                    .shells
                    .list()
                    .iter()
                    .any(|(_, _, running)| *running);
                let message = tree.settle(busy);
                if tree.has_conflicts() {
                    live.runtime.manager().worktree_merge_conflict();
                }
                let status = if tree.report().and_then(|r| r["removed"].as_bool()) == Some(true) {
                    "removed"
                } else {
                    "kept"
                };
                record_worktree(&live.runtime, &self.id, tree, status);
                output.content.push_str(&format!("\n\n({message})"));
            }
            {
                let mut state = self.state.lock().unwrap();
                if superseded(&state) {
                    return;
                }
                // A message came in just as it finished: carry on with it.
                if ok && live.inbox.wants_turn() {
                    continue;
                }
                state.status = match output.is_error {
                    true => Status::Failed,
                    false => Status::Completed,
                };
                state.took = Some(state.started.elapsed());
                state.updated_at = crate::session::now();
                state.handle = None;
                if let Some((ticket, _slot)) = state.execution.take() {
                    use crate::runtime::TaskState;
                    ticket.finish(
                        if output.is_error {
                            TaskState::Failed
                        } else {
                            TaskState::Completed
                        },
                        None,
                    );
                }
                state.output = Some(output.clone());
                // Pushed under the lock, so nobody sees it finished but unreported.
                let report = self.notification(&state);
                self.shared.parent.push_completion(self.key(run), report);
            }
            if output.is_error {
                self.log(json!({"type": "error", "text": truncate(&output.content, MAX_TRANSCRIPT_BYTES)}));
            }
            self.report(Some(&output));
            let snapshot = OwnedSnapshot { messages, epoch };
            self.save(Some(&snapshot));
            self.changed.notify_waiters();
            live.runtime.changed();
            return;
        }
    }

    /// Stops the running run (only run `run`, if given). `note` says why, for
    /// the parent, and whether that starts a turn there.
    fn stop(self: &Arc<Self>, run: Option<u64>, note: Option<(&str, bool)>) -> bool {
        let live = {
            let mut state = self.state.lock().unwrap();
            if state.status != Status::Running || run.is_some_and(|r| r != state.run) {
                return false;
            }
            if let Some(handle) = state.handle.take() {
                handle.abort();
            }
            state.status = Status::Stopped;
            if let Some((ticket, _slot)) = state.execution.take() {
                ticket.finish(crate::runtime::TaskState::Cancelled, None);
            }
            state.updated_at = crate::session::now();
            state.took = Some(state.started.elapsed());
            state.output = Some(self.stopped(note.map_or("It was stopped", |(why, _)| why)));
            if let Some((_, wake)) = note {
                let report = self.notification(&state);
                self.shared
                    .parent
                    .push_report(self.key(state.run), report, wake);
            }
            state.live.clone()
        };
        if let Some(live) = &live {
            live.runtime.shells.stop_pending();
            live.runtime.mcp_tasks().stop_all();
            live.runtime.changed();
        }
        self.log(json!({"type": "note", "text": "已停止"}));
        self.changed.notify_waiters();
        self.report(None);
        self.save(None);
        // Its conversation, once the aborted run has let go of it.
        if let (Some(live), Ok(runtime)) = (live, tokio::runtime::Handle::try_current()) {
            let child = self.clone();
            runtime.spawn(async move {
                let mut agent = live.agent.lock().await;
                if child.is_running() {
                    return;
                }
                agent.finish_cancelled().await;
                let messages = agent.conversation();
                let epoch = agent.round_epoch();
                drop(agent);
                let snapshot = OwnedSnapshot { messages, epoch };
                child.save(Some(&snapshot));
            });
        }
        true
    }

    /// The outcome of a run that was stopped, for the reason `why`.
    fn stopped(&self, why: &str) -> ToolOutput {
        let mut text = format!(
            "{why} before it finished. Changes it made so far remain; message_agent continues it where it was."
        );
        if let Some(said) = self.last_said() {
            text.push_str(&format!("\n\nIt said last:\n{said}"));
        }
        ToolOutput::error(text)
    }

    /// What it wrote last in this run.
    fn last_said(&self) -> Option<String> {
        let transcript = self.transcript.lock().unwrap();
        let run = transcript
            .entries
            .iter()
            .rev()
            .take_while(|entry| entry["type"] != "user");
        let said = run
            .filter(|entry| entry["type"] == "text" || entry["type"] == "error")
            .filter_map(|entry| entry["text"].as_str().map(str::trim))
            .find(|text| !text.is_empty())?;
        Some(truncate(said, MAX_LAST_SAID_BYTES))
    }

    /// What the parent is told when the run in `state` ended.
    fn notification(&self, state: &State) -> String {
        let report = state
            .output
            .as_ref()
            .map_or("", |output| output.content.as_str());
        format!(
            "<subagent-notification>\n<agent_id>{}</agent_id>\n<agent>{}</agent>\n<status>{}</status>\n\
             <report>\n{report}\n</report>\n</subagent-notification>",
            self.id,
            self.label(),
            state.status.as_str(),
        )
    }

    /// How far the run in `state`, this child's (locked), has got: its tool
    /// calls and time, and while it runs its latest call.
    fn progress(&self, state: &State) -> String {
        let calls = self.tool_calls.load(Ordering::Relaxed);
        let secs = state
            .took
            .unwrap_or_else(|| state.started.elapsed())
            .as_secs();
        let mut progress = format!("{calls} tool calls in {secs}s");
        if state.status == Status::Running
            && let Some(last) = &*self.last_call.lock().unwrap()
        {
            progress.push_str(&format!(", latest {last}"));
        }
        progress
    }

    /// How it is doing, for the frontends.
    fn snapshot(&self) -> Value {
        // Git runs outside the lock, which others take to look at the run.
        let (live, saved) = {
            let state = self.state.lock().unwrap();
            (state.live.clone(), state.worktree.clone())
        };
        let worktree = match &live {
            Some(live) => live.worktree.as_ref().map(Worktree::checkout),
            None => saved.map(|mut tree| {
                let dir = tree["dir"].as_str().unwrap_or_default();
                tree["exists"] = json!(std::path::Path::new(dir).exists());
                tree
            }),
        };
        let state = self.state.lock().unwrap();
        let took = state.took.unwrap_or_else(|| state.started.elapsed());
        json!({
            "id": self.id,
            "agent_type": self.agent_type,
            "parent_tool_call_id": self.parent_tool_call_id,
            "color": self.color,
            "description": self.description,
            "label": self.label(),
            "model": self.model,
            "effort": self.effort,
            "updated_at": state.updated_at,
            "status": state.status.as_str(),
            "background": self.background.load(Ordering::Relaxed),
            "tool_calls": self.tool_calls.load(Ordering::Relaxed),
            "last_call": *self.last_call.lock().unwrap(),
            "seconds": took.as_secs(),
            "runtime": live.as_ref().map(|l| l.runtime.snapshot()),
            // Where an isolated subagent's changes live, so a frontend can
            // point the user at its branch; null for one working in the
            // conversation's own checkout.
            "worktree": worktree,
        })
    }

    fn detail(&self) -> Value {
        let mut detail = self.snapshot();
        detail["transcript"] = json!(self.transcript.lock().unwrap().entries);
        detail
    }

    /// Reports how it is doing, with the report of a run that just ended.
    fn report(&self, output: Option<&ToolOutput>) {
        let mut event = self.snapshot();
        event["type"] = json!("subagent_status");
        if let Some(output) = output {
            event["report"] = json!(truncate(&output.content, MAX_EVENT_REPORT_BYTES));
            event["is_error"] = json!(output.is_error);
        }
        self.shared.report(&event);
    }

    /// Saves the conversation now and then while it runs, so that little is
    /// lost if the app goes.
    fn saver(self: &Arc<Self>) -> crate::agent::OnRound {
        let child = Arc::downgrade(self);
        let last = Mutex::new(Instant::now());
        Arc::new(move |snapshot, checkpoint| {
            let Some(child) = child.upgrade() else {
                return Ok(());
            };
            {
                let mut last = last.lock().unwrap();
                if !checkpoint && last.elapsed() < SAVE_EVERY {
                    return Ok(());
                }
                *last = Instant::now();
            }
            if !child.save(Some(snapshot)) && checkpoint {
                anyhow::bail!("could not save the subagent recovery snapshot");
            }
            Ok(())
        })
    }

    /// Whether the model has the last run's report, or needs none.
    fn reported(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.status != Status::Running && !self.shared.parent.holds(&self.key(state.run))
    }

    /// Saves how it is doing, and its conversation if given.
    fn save(&self, snapshot: Option<&dyn crate::agent::RoundSnapshot>) -> bool {
        let Some(store) = self.shared.store.lock().unwrap().clone() else {
            return false;
        };
        let mut saving = self.saving.lock().unwrap();
        if saving.forgotten {
            return false;
        }
        let mut record = self.snapshot();
        let reported = self.reported();
        {
            let state = self.state.lock().unwrap();
            record["position"] = json!(self.position);
            record["run"] = json!(state.run);
            record["tools"] = json!(self.tools);
            record["reported"] = json!(reported);
            record["report"] = json!(state.output.as_ref().map(|output| &output.content));
        }
        // The transcript is saved apart from the record, so a save writes the
        // entries that changed; a backend that keeps it in the record gets
        // every entry. The marks are taken under the lock and released only
        // once the store has committed them.
        let (transcript, stamp) = self
            .transcript
            .lock()
            .unwrap()
            .changes(!store.supports_subagent_transcript_items());
        let incremental = snapshot.is_some() && store.supports_subagent_incremental();
        let plan = snapshot
            .filter(|_| incremental)
            .map(|snapshot| saving.plan(snapshot.round_len(), snapshot.round_epoch()));
        let result = match (plan, snapshot) {
            (Some(plan), Some(snapshot)) => {
                let tail = snapshot.round_tail(plan.from);
                if tail.len() != plan.total.saturating_sub(plan.from) {
                    Err(anyhow::anyhow!(
                        "subagent snapshot length mismatch: {} != {} - {}",
                        tail.len(),
                        plan.total,
                        plan.from
                    ))
                } else {
                    store.save_subagent_from(
                        self.position,
                        &record,
                        &transcript,
                        &tail,
                        plan.from,
                        plan.total,
                        plan.generation,
                    )
                }
            }
            (_, Some(snapshot)) => {
                let messages = snapshot.conversation();
                store.save_subagent(self.position, &record, &transcript, Some(&messages))
            }
            (_, None) => store.save_subagent(self.position, &record, &transcript, None),
        };
        {
            let mut marks = self.transcript.lock().unwrap();
            match &result {
                Ok(true) => marks.committed(&transcript, stamp),
                Ok(false) => {}
                Err(_) => marks.failed(),
            }
        }
        let saved = matches!(result, Ok(true));
        saving.record = saved;
        saving.reported = reported;
        if snapshot.is_some() {
            saving.messages = saved;
        }
        if let Some(snapshot) = snapshot {
            let total = snapshot.round_len();
            match (&plan, &result) {
                (Some(plan), Ok(true)) => saving.committed(plan),
                (None, Ok(true)) => {
                    let committed = SavePlan {
                        from: 0,
                        total,
                        generation: saving.generation,
                        epoch: snapshot.round_epoch(),
                        full: true,
                    };
                    saving.committed(&committed);
                }
                (_, _) => saving.failed(),
            }
        }
        drop(saving);
        if let Err(e) = result {
            let message = format!("subagent {} was not saved: {e:#}", self.id);
            self.shared
                .report(&json!({"type": "hook", "message": message}));
        }
        saved
    }

    /// Saves what is not saved as it is now.
    fn sync(&self) {
        let (record, messages) = {
            let saving = self.saving.lock().unwrap();
            (
                saving.record && saving.reported == self.reported(),
                saving.messages,
            )
        };
        let live = {
            let state = self.state.lock().unwrap();
            // A running one saves its conversation itself.
            let due = !messages && state.status != Status::Running;
            state.live.clone().filter(|_| due)
        };
        if record && live.is_none() {
            return;
        }
        let snapshot = live.and_then(|live| {
            let agent = live.agent.try_lock().ok()?;
            Some(OwnedSnapshot {
                messages: agent.conversation(),
                epoch: agent.round_epoch(),
            })
        });
        self.save(
            snapshot
                .as_ref()
                .map(|snapshot| snapshot as &dyn RoundSnapshot),
        );
    }
}

/// A run's result: the last text it wrote, or why there is none.
fn outcome(agent: &Agent, start: usize, result: Result<()>, tool_calls: usize) -> ToolOutput {
    let report = spill::shorten(agent.last_text(start).trim(), MAX_RESULT_BYTES, "agent");
    match result {
        Ok(()) if report.is_empty() => ToolOutput::error(
            "The subagent finished without a report. Ask it for one with message_agent.",
        ),
        Ok(()) => ToolOutput::ok(report),
        Err(e) => ToolOutput::error(format!(
            "The subagent failed after {tool_calls} tool calls: {e:#}\nChanges it made so far remain; \
             message_agent continues it where it was.{}",
            if report.is_empty() {
                String::new()
            } else {
                format!("\n\nIt said last:\n{report}")
            }
        )),
    }
}

/// `name` and the argument of `input` that says most about the call, in a
/// line: `bash: cargo test`, `edit: src/main.rs`.
fn call_summary(name: &str, input: &Value) -> String {
    const KEYS: [&str; 7] = [
        "command",
        "path",
        "pattern",
        "file_path",
        "url",
        "query",
        "name",
    ];
    match KEYS
        .iter()
        .find_map(|k| input.get(*k)?.as_str().filter(|v| !v.is_empty()))
    {
        Some(arg) => format!("{name}: {}", crate::util::one_line(arg, 80)),
        None => name.to_string(),
    }
}

/// Reports a subagent's progress and keeps its transcript for the detail
/// view: prompts, replies, tool calls with their outputs, and a failed
/// run's error.
struct SubObserver<'a> {
    child: &'a Child,
    text: String,
    /// Calls whose script called tools. They count through those.
    scripts: std::collections::HashSet<String>,
}

impl SubObserver<'_> {
    fn flush_text(&mut self) {
        if self.text.is_empty() {
            return;
        }
        self.child.transcript.lock().unwrap().push(json!({
            "type": "text",
            "text": std::mem::take(&mut self.text),
        }));
    }
}

impl Observer for SubObserver<'_> {
    fn on_text_delta(&mut self, text: &str) {
        self.text.push_str(text);
    }
    fn on_text_end(&mut self) {
        self.flush_text();
    }
    fn on_hook(&mut self, message: &str) {
        self.flush_text();
        self.child
            .transcript
            .lock()
            .unwrap()
            .push(json!({"type": "note", "text": message}));
    }
    fn on_tool_call(&mut self, name: &str, input: &Value) {
        self.on_tool_call_id("", name, input);
    }
    fn on_tool_call_id(&mut self, id: &str, name: &str, input: &Value) {
        let child = self.child;
        self.flush_text();
        child.tool_calls.fetch_add(1, Ordering::Relaxed);
        *child.last_call.lock().unwrap() = Some(call_summary(name, input));
        child.transcript.lock().unwrap().push(json!({
            "type": "tool",
            "id": id,
            "name": name,
            "input": input,
        }));
        child.shared.report(&json!({
            "type": "subagent",
            "id": child.id,
            "parent_tool_call_id": child.parent_tool_call_id,
            "label": child.label(),
            "color": child.color,
            "background": child.background.load(Ordering::Relaxed),
            "tool": name,
            "input": input,
        }));
    }
    fn on_tool_call_nested(&mut self, parent: &str, id: &str, name: &str, input: &Value, at: u64) {
        self.on_tool_call_timed(id, name, input, at);
        // The script itself was counted when it started.
        if self.scripts.insert(parent.to_string()) {
            self.child.tool_calls.fetch_sub(1, Ordering::Relaxed);
        }
    }
    fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
        self.on_tool_result_id("", name, output);
    }
    fn on_tool_result_id(&mut self, id: &str, _name: &str, output: &ToolOutput) {
        // Parent checkpoints may include other agents' edits to the same path.
        // Capture just this tool's changes while both versions are available.
        let change = output.change.as_ref().and_then(|file| {
            let before = file.before.as_deref().unwrap_or_default();
            if before == file.after || before.len().max(file.after.len()) > 2 * 1024 * 1024 {
                return None;
            }
            let diff = similar::TextDiff::configure()
                .timeout(Duration::from_millis(100))
                .diff_lines(before, &file.after);
            let mut added = 0;
            let mut removed = 0;
            for op in diff
                .ops()
                .iter()
                .filter(|op| op.tag() != similar::DiffTag::Equal)
            {
                added += op.new_range().len();
                removed += op.old_range().len();
            }
            let patch = diff.unified_diff().context_radius(0).to_string();
            Some(json!({
                "path": file.path, "added": added, "removed": removed,
                "diff": truncate(&patch, MAX_TRANSCRIPT_BYTES),
            }))
        });
        let mut transcript = self.child.transcript.lock().unwrap();
        // A result fills in an entry made earlier, so the entry that changes
        // is marked where it is found rather than saved as a new tail.
        let found = transcript.entries.iter().rposition(|entry| {
            entry["type"] == "tool"
                && entry.get("output").is_none()
                && (id.is_empty() || entry["id"].as_str() == Some(id))
        });
        let Some(index) = found else { return };
        let entry = &mut transcript.entries[index];
        entry["output"] = json!(truncate(&output.content, MAX_TRANSCRIPT_BYTES));
        entry["is_error"] = json!(output.is_error);
        if let Some(change) = change {
            entry["change"] = change;
        }
        if !output.images.is_empty() {
            entry["images"] = json!(output.images);
        }
        transcript.touch(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_entry(id: &str) -> Value {
        json!({"type": "tool", "id": id, "name": "bash", "input": {}})
    }

    #[test]
    fn transcript_writes_only_the_entries_that_changed() {
        let mut transcript = Transcript::saved(vec![tool_entry("a"), tool_entry("b")]);
        // A result fills in an earlier entry while a reply appends a new one.
        transcript.entries[0]["output"] = json!("done");
        transcript.touch(0);
        transcript.push(json!({"type": "text", "text": "hello"}));

        let (write, stamp) = transcript.changes(false);
        assert!(!write.full);
        assert_eq!(write.len, 3);
        assert_eq!(write.generation, 0);
        let marked: Vec<usize> = write.entries.iter().map(|(index, _)| *index).collect();
        assert_eq!(marked, [0, 2], "entry 1 is untouched and stays unwritten");
        assert_eq!(write.entries[0].1["output"], json!("done"));
        transcript.committed(&write, stamp);
        assert!(transcript.dirty.is_empty());

        // Nothing changed: the next save writes no entries at all.
        let (idle, stamp) = transcript.changes(false);
        assert!(idle.entries.is_empty());
        assert_eq!(idle.len, 3);
        transcript.committed(&idle, stamp);

        // An entry changed while a save is in flight keeps its newer mark.
        let (inflight, stamp) = transcript.changes(false);
        assert!(inflight.entries.is_empty());
        transcript.entries[2]["text"] = json!("hello again");
        transcript.touch(2);
        transcript.committed(&inflight, stamp);
        assert_eq!(transcript.dirty.keys().copied().collect::<Vec<_>>(), [2]);
        let (next, _) = transcript.changes(false);
        assert_eq!(next.entries.len(), 1);
        assert_eq!(next.entries[0].1["text"], json!("hello again"));
    }

    #[test]
    fn transcript_rewrites_after_a_failure_or_for_a_whole_record() {
        let mut transcript = Transcript::saved(vec![tool_entry("a")]);
        transcript.push(json!({"type": "note", "text": "x"}));
        // A backend that keeps the transcript in the record gets every entry.
        let (whole, _) = transcript.changes(true);
        assert!(whole.full);
        assert_eq!(whole.entries.len(), 2);
        assert_eq!(whole.generation, 1);
        transcript.committed(&whole, transcript.stamp);
        let (append, _) = transcript.changes(false);
        assert!(!append.full, "a commit makes the next save incremental");
        assert_eq!(append.generation, 1);

        transcript.touch(1);
        transcript.failed();
        let (retry, _) = transcript.changes(false);
        assert!(retry.full, "a failed save rewrites every entry");
        assert_eq!(retry.entries.len(), 2);
        assert_eq!(retry.generation, 2);

        // Nothing committed yet: the first save writes everything too.
        let mut fresh = Transcript::default();
        fresh.push(tool_entry("a"));
        let (first, _) = fresh.changes(false);
        assert!(first.full);
        assert_eq!(first.len, 1);
        assert_eq!(first.generation, 1);
    }

    #[test]
    fn save_plan_starts_full_and_appends_with_a_rewritable_tail() {
        let mut saving = Saving::default();
        let first = saving.plan(3, 0);
        assert!(first.full);
        assert_eq!(first.from, 0);
        assert_eq!(first.generation, 1);
        saving.committed(&first);
        assert_eq!(saving.saved_prefix, 3);
        assert_eq!(saving.saved_total, 3);
        assert_eq!(saving.dirty_from, 2);

        let append = saving.plan(5, 0);
        assert!(!append.full);
        assert_eq!(append.from, 2, "the last saved message may still change");
        assert_eq!(append.total, 5);
        assert_eq!(append.generation, 1);
        saving.committed(&append);
        assert_eq!(saving.saved_prefix, 5);
        assert_eq!(saving.dirty_from, 4);
        assert_eq!(saving.saved_total, 5);
    }

    #[test]
    fn save_plan_rewrites_on_epoch_change_truncation_or_uncertainty() {
        let mut saving = Saving::default();
        let first = saving.plan(4, 7);
        assert!(first.full);
        saving.committed(&first);
        assert_eq!(saving.epoch, 7);

        // Compaction, rewind, reload or another rewrite bumps the epoch.
        let rewritten = saving.plan(6, 8);
        assert!(rewritten.full);
        assert_eq!(rewritten.from, 0);
        assert_eq!(rewritten.generation, 2);
        saving.committed(&rewritten);
        assert_eq!(saving.generation, 2);
        assert_eq!(saving.epoch, 8);

        // Truncated history also restarts from zero.
        let truncated = saving.plan(2, 8);
        assert!(truncated.full);
        assert_eq!(truncated.from, 0);
        assert_eq!(truncated.generation, 3);
        saving.committed(&truncated);
        assert_eq!(saving.saved_prefix, 2);
    }

    #[test]
    fn failed_save_does_not_advance_the_trusted_prefix() {
        let mut saving = Saving::default();
        let first = saving.plan(3, 0);
        saving.committed(&first);
        let next = saving.plan(6, 0);
        assert_eq!(next.from, 2);
        saving.failed();
        assert_eq!(
            saving.saved_prefix, 3,
            "prefix is only advanced after commit"
        );
        assert_eq!(saving.saved_total, 3);
        assert_eq!(saving.generation, 1);
        let retry = saving.plan(6, 0);
        assert!(retry.full, "a failed save falls back to a full rewrite");
        assert_eq!(retry.from, 0);
        assert_eq!(retry.generation, 2);
        saving.committed(&retry);
        assert_eq!(saving.saved_prefix, 6);
        assert_eq!(saving.dirty_from, 5);
    }
}
