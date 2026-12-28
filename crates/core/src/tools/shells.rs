//! Commands `bash` runs in the background (`run_in_background`), such as dev
//! servers, watchers and long builds. Each conversation has its own set:
//! `bash_output` reads what one printed since the last look, `kill_shell`
//! stops one, and a command that exits by itself is reported through the
//! conversation's inbox. They outlive the turn that started them; clearing
//! or dropping the conversation kills them.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use crate::runtime::{
    TaskKind, TaskState, Ticket,
    executor::{Executors, TaskExecutor},
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{Notify, OwnedSemaphorePermit};

use super::bash::spawn;
use super::{Tool, ToolOutput, parse_input};
use crate::agent::Inbox;
use crate::runtime::process::{PIPE_GRACE, Process, WaitResult};
use crate::runtime::{Runtime, supervisor::Exit};

/// Output kept per command; older output is dropped first.
const MAX_BUFFER_BYTES: usize = 1024 * 1024;
/// Output `bash_output` returns at once: the newest part of what is new.
const MAX_OUTPUT_BYTES: usize = 30_000;
/// Once output no longer fits in memory it is also written to a private log
/// file, up to this many bytes, so the dropped part stays recoverable.
const MAX_LOG_BYTES: usize = 64 << 20;
/// Logs not changed for this long are removed, once per process, when the
/// first log is created.
const LOG_KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Task,
    Service,
}

pub fn current() -> Option<Arc<Shells>> {
    crate::runtime::current().map(|r| r.shells.clone())
}

/// One conversation's background commands.
pub struct Shells {
    /// Where a command that exits by itself is reported.
    pub(crate) inbox: Arc<Inbox>,
    executors: Arc<Executors>,
    /// The conversation runtime this table belongs to, for change events.
    runtime: OnceLock<Weak<Runtime>>,
}

impl TaskExecutor for Shell {
    fn id(&self) -> &str {
        &self.id
    }
    fn running(&self) -> bool {
        self.running()
    }
}

pub(crate) struct Adopted {
    shell: Arc<Shell>,
    inbox: Arc<Inbox>,
    permit: OwnedSemaphorePermit,
}

impl Adopted {
    pub(crate) fn id(&self) -> &str {
        &self.shell.id
    }
    pub(crate) fn shell(&self) -> Arc<Shell> {
        self.shell.clone()
    }
    pub(crate) fn push(&self, bytes: &[u8]) {
        self.shell.state.lock().unwrap().push(bytes);
    }
    pub(crate) fn finish(self, exit: Exit) {
        self.shell.complete(exit, &self.inbox, self.permit);
    }
}

pub(crate) struct Shell {
    pub(crate) id: String,
    ticket: Option<Ticket>,
    command: String,
    started: Instant,
    state: Mutex<ShellState>,
    /// Wakes the watcher task to stop the process group itself, rather than
    /// aborting it while it may still be draining the pipes.
    stop: Notify,
    pub(crate) kind: Kind,
    changed: Notify,
    /// Weak runtime, to publish process table changes without holding locks.
    runtime: Weak<Runtime>,
}

struct ShellState {
    output: Vec<u8>,
    /// Bytes dropped from the front of `output` to keep it bounded.
    dropped: usize,
    /// Bytes of the whole output `bash_output` has returned.
    read: usize,
    status: Status,
    /// Full output, created once `output` starts dropping its front.
    log: Option<Log>,
    /// Whether creating the log failed; do not retry on every chunk.
    log_failed: bool,
}

/// A large output's whole text, readable by its owner only.
struct Log {
    path: PathBuf,
    file: std::fs::File,
    written: usize,
    truncated: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Running,
    /// Still active. Some(wake) requests a user-facing report after reaping.
    Stopping(Option<bool>),
    /// The exit code; `None` when a signal ended it.
    Exited(Option<i32>),
    TimedOut,
    Killed,
}

impl Status {
    fn active(self) -> bool {
        matches!(self, Self::Running | Self::Stopping(_))
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let path = state.log.take().map(|log| log.path);
        drop(state);
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Shells {
    pub fn new(inbox: Arc<Inbox>) -> Self {
        Self::with_executors(inbox, Arc::default())
    }

    pub(crate) fn with_executors(inbox: Arc<Inbox>, executors: Arc<Executors>) -> Self {
        Self {
            inbox,
            executors,
            runtime: OnceLock::new(),
        }
    }

    /// Ties this table to its conversation runtime, so process starts and
    /// endings reach runtime listeners without a poll.
    pub(crate) fn attach_runtime(&self, runtime: &Weak<Runtime>) {
        let _ = self.runtime.set(runtime.clone());
    }

    fn notify_runtime(&self) {
        if let Some(runtime) = self.runtime.get().and_then(Weak::upgrade) {
            runtime.changed();
        }
    }

    /// Starts `command` in the background; returns its id.
    pub async fn start(
        &self,
        command: &str,
        kind: Kind,
        execution: super::scheduling::Guard,
    ) -> Result<String, String> {
        let permit = self.executors.try_process()?;
        let process = spawn(command, execution, None, kind == Kind::Service).await?;
        Ok(self.adopt(command, kind, process, permit))
    }

    pub(crate) async fn reserve(&self) -> OwnedSemaphorePermit {
        self.executors.reserve_process().await
    }

    fn handle(
        &self,
        id: String,
        command: &str,
        kind: Kind,
        started: Instant,
        ticket: Option<Ticket>,
    ) -> Arc<Shell> {
        Arc::new(Shell {
            id,
            ticket,
            command: command.to_string(),
            started,
            state: Mutex::new(ShellState {
                output: Vec::new(),
                dropped: 0,
                read: 0,
                status: Status::Running,
                log: None,
                log_failed: false,
            }),
            stop: Notify::new(),
            kind,
            changed: Notify::new(),
            runtime: self.runtime.get().cloned().unwrap_or_default(),
        })
    }

    pub(crate) fn resume(
        &self,
        ticket: Ticket,
        handle: Option<String>,
        service: bool,
        elapsed: u64,
        permit: OwnedSemaphorePermit,
    ) -> Adopted {
        let id = handle.unwrap_or_else(|| self.executors.processes.next_id("shell"));
        let kind = if service { Kind::Service } else { Kind::Task };
        let now = Instant::now();
        let started = now
            .checked_sub(std::time::Duration::from_millis(elapsed))
            .unwrap_or(now);
        let shell = self.handle(id, "recovered local command", kind, started, Some(ticket));
        Adopted {
            shell,
            inbox: self.inbox.clone(),
            permit,
        }
    }

    pub(crate) fn adopt(
        &self,
        command: &str,
        kind: Kind,
        mut process: Process,
        permit: OwnedSemaphorePermit,
    ) -> String {
        let shell = self.handle(
            self.executors.processes.next_id("shell"),
            command,
            kind,
            process.started,
            crate::runtime::ticket(),
        );
        // Only a stable id crosses a conversation boundary, never command text.
        process.background(shell.id.clone());
        self.executors.processes.register(shell.clone());
        if let Some(ticket) = &shell.ticket {
            let weak = Arc::downgrade(&shell);
            ticket.handoff(
                &shell.id,
                if kind == Kind::Service {
                    TaskKind::Service
                } else {
                    TaskKind::BackgroundProcess
                },
                move || {
                    if let Some(shell) = weak.upgrade() {
                        shell.kill(Some(true));
                    }
                },
            );
        }
        let watched = shell.clone();
        let inbox = self.inbox.clone();
        tokio::spawn(async move {
            watched.watch(process, &inbox, permit).await;
        });
        self.notify_runtime();
        shell.id.clone()
    }

    pub fn clear_finished(&self) -> usize {
        self.executors.processes.clear_finished()
    }

    pub(crate) fn get(&self, id: &str) -> Result<Arc<Shell>, String> {
        self.executors.processes.get(id, "background command")
    }

    /// Kills every command still running; returns how many there were.
    pub fn kill_all(&self) -> usize {
        // Kills happen outside the table lock: their runtime notifications
        // read the snapshot, which locks the table.
        let shells = self.executors.processes.all();
        shells.iter().filter(|shell| shell.kill(None)).count()
    }

    /// Kills the command `id` for the user (`/stop`), telling the model at
    /// its next request or, when idle, by starting a turn; false if it had
    /// ended already.
    pub fn stop(&self, id: &str) -> Result<bool, String> {
        self.stop_for_user(id, true)
    }

    pub fn stop_for_user(&self, id: &str, wake: bool) -> Result<bool, String> {
        let shell = self.get(id)?;
        Ok(shell.kill(Some(wake)))
    }

    /// Wait for the same watcher even if another caller requested the stop.
    pub async fn stop_and_wait(&self, id: &str, wake: bool) -> Result<bool, String> {
        let shell = self.get(id)?;
        let killed = shell.kill(Some(wake));
        shell.finished().await;
        Ok(killed)
    }

    pub async fn drain(&self) {
        for shell in self.executors.processes.running() {
            shell.finished().await;
        }
    }

    pub fn stop_all(&self) -> usize {
        let shells = self.executors.processes.all();
        shells.iter().filter(|s| s.kill(Some(true))).count()
    }

    /// Kills every command and forgets them, for a new conversation.
    pub fn reset(&self) {
        self.kill_all();
        self.executors.processes.clear();
    }

    /// `(id, command, running)` for each command, oldest first.
    pub fn list(&self) -> Vec<(String, String, bool)> {
        self.executors
            .processes
            .all()
            .iter()
            .map(|s| (s.id.clone(), s.command.clone(), s.running()))
            .collect()
    }

    pub(crate) fn snapshot(&self) -> Vec<Value> {
        self.executors.processes.all()
            .iter()
            .filter(|s| s.running())
            .map(|s| {
                json!({
                    "id": s.id, "runtime_task": s.ticket.as_ref().map(Ticket::id), "command": crate::util::ellipsize(&s.command, 160),
                    "service": s.kind == Kind::Service,
                    "elapsed_ms": s.started.elapsed().as_millis() as u64,
                })
            })
            .collect()
    }

    pub fn pending(&self) -> usize {
        self.executors
            .processes
            .all()
            .iter()
            .filter(|s| s.kind == Kind::Task && s.running())
            .count()
    }

    /// The running commands that [`Shells::pending`] counts.
    pub(crate) fn pending_tasks(&self) -> Vec<Arc<Shell>> {
        let list = self.executors.processes.all();
        let pending = list.iter().filter(|s| s.kind == Kind::Task && s.running());
        pending.cloned().collect()
    }

    pub fn stop_pending(&self) -> usize {
        let shells = self.executors.processes.all();
        shells
            .iter()
            .filter(|s| s.kind == Kind::Task && s.kill(None))
            .count()
    }

    pub fn acknowledge(&self, id: &str) {
        self.inbox.acknowledge(id);
    }

    pub async fn input_wanted(&self) {
        self.inbox.input_wanted().await;
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        self.kill_all();
    }
}

impl Shell {
    pub(crate) fn running(&self) -> bool {
        self.status().active()
    }

    fn notify_runtime(&self) {
        if let Some(runtime) = self.runtime.upgrade() {
            runtime.changed();
        }
    }

    pub(crate) async fn finished(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self.running() {
                return;
            }
            changed.await;
        }
    }

    /// The status, exit code and (once ended) output, read under one lock so
    /// that an explicit collection acknowledges exactly the completion it saw.
    pub(crate) fn result_with_output(&self) -> Value {
        let mut state = self.state.lock().unwrap();
        let (status, code) = match state.status {
            Status::Running | Status::Stopping(_) => ("running", None),
            Status::Exited(Some(0)) => ("completed", Some(0)),
            Status::Exited(code) => ("failed", code),
            Status::TimedOut => ("timed_out", None),
            Status::Killed => ("stopped", None),
        };
        let mut result = json!({"task_id": self.id, "status": status, "exit_code": code});
        if !state.status.active() {
            result["output"] = json!(state.format_output(&self.id, self.started));
        }
        result
    }
    fn status(&self) -> Status {
        self.state.lock().unwrap().status
    }

    /// Collects the output until the command exits, then reports it exactly
    /// once. A stop request wakes this task instead of aborting it, so the
    /// process group is killed and the pipes are drained before anyone is
    /// told the command ended.
    async fn watch(&self, mut process: Process, inbox: &Inbox, permit: OwnedSemaphorePermit) {
        let (stdout, stderr) = (process.child().stdout.take(), process.child().stderr.take());
        let mut reading =
            std::pin::pin!(async { tokio::join!(self.pump(stdout), self.pump(stderr)) });
        let mut read_done = false;
        let mut waited: Option<WaitResult> = None;
        loop {
            let stop = self.stop.notified();
            tokio::pin!(stop);
            // Register before checking the status, so a kill racing with the
            // start of this task is not missed.
            stop.as_mut().enable();
            if self.status() != Status::Running {
                break;
            }
            if read_done {
                tokio::select! {
                    biased;
                    _ = &mut stop => break,
                    status = process.wait() => {
                        waited = Some(status);
                        break;
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = &mut stop => break,
                    _ = &mut reading => read_done = true,
                    status = process.wait() => {
                        waited = Some(status);
                        break;
                    }
                }
            }
        }
        if !matches!(waited, Some(Ok(Ok(_)))) {
            process.terminate().await;
        }
        if !read_done {
            let _ = tokio::time::timeout(PIPE_GRACE, reading).await;
        }
        drop(process);
        let exit = match waited {
            None => Exit::Cancelled,
            Some(Err(_)) => Exit::TimedOut,
            Some(Ok(result)) => Exit::Exited(result.ok().and_then(|s| s.code())),
        };
        self.complete(exit, inbox, permit);
    }

    fn complete(&self, exit: Exit, inbox: &Inbox, permit: OwnedSemaphorePermit) {
        let mut state = self.state.lock().unwrap();
        let user_stop = match state.status {
            Status::Stopping(wake) => {
                state.status = Status::Killed;
                wake
            }
            _ => {
                let (status, how) = match exit {
                    Exit::TimedOut => (Status::TimedOut, "timed out".to_string()),
                    Exit::Cancelled => (Status::Killed, "was cancelled".into()),
                    Exit::Interrupted => {
                        (Status::Exited(None), "lost its execution context".into())
                    }
                    Exit::Exited(code) => {
                        let how = match code {
                            Some(code) => format!("exited with code {code}"),
                            None => "was ended by a signal".to_string(),
                        };
                        (Status::Exited(code), how)
                    }
                };
                state.status = status;
                inbox.push_completion(
                    self.id.clone(),
                    format!("<shell-notification>\nBackground command {} (`{}`) {how}. Read its output with bash_output.\n</shell-notification>",
                        self.id, crate::util::ellipsize(&self.command, 200)),
                );
                None
            }
        };
        drop(permit);
        if let Some(ticket) = &self.ticket {
            let (outcome, code) = if state.status == Status::Killed {
                (TaskState::Cancelled, None)
            } else {
                exit.outcome()
            };
            ticket.finish(outcome, code);
        }
        drop(state);
        if let Some(wake) = user_stop {
            inbox.push(format!("<shell-notification>\nThe user stopped background command {}.\n</shell-notification>", self.id), wake);
        }
        self.changed.notify_waiters();
        self.notify_runtime();
    }

    /// Appends a stream to the output as it arrives.
    async fn pump(&self, stream: Option<impl AsyncRead + Unpin>) {
        let Some(mut stream) = stream else { return };
        let mut buf = [0u8; 8192];
        loop {
            let n = match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            let mut state = self.state.lock().unwrap();
            state.push(&buf[..n]);
        }
    }

    /// Kills the command if it still runs; returns whether it did. The
    /// watcher task kills the process group and drains the pipes; it is
    /// woken here rather than aborted so no output or cleanup is lost.
    pub(crate) fn kill(&self, report: Option<bool>) -> bool {
        {
            let mut state = self.state.lock().unwrap();
            if state.status != Status::Running {
                return false;
            }
            state.status = Status::Stopping(report);
        }
        if let Some(ticket) = &self.ticket {
            ticket.cancelling();
        }
        self.stop.notify_waiters();
        self.notify_runtime();
        true
    }

    /// The output since the last call (its newest part if there is too
    /// much), and whether the command has ended, read under one lock.
    pub(crate) fn take_output(&self) -> (String, bool) {
        let mut state = self.state.lock().unwrap();
        let finished = !state.status.active();
        (state.format_output(&self.id, self.started), finished)
    }
}

impl ShellState {
    /// Appends output to the bounded window, persisting the whole text to a
    /// log file once the window starts dropping bytes.
    fn push(&mut self, bytes: &[u8]) {
        if self.log.is_none()
            && !self.log_failed
            && self.output.len() + bytes.len() > MAX_BUFFER_BYTES
        {
            match create_log() {
                Ok((file, path)) => {
                    self.log = Some(Log {
                        path,
                        file,
                        written: 0,
                        truncated: false,
                    });
                }
                Err(_) => self.log_failed = true,
            }
            if self.log.is_some() {
                // Everything still in memory predates the log: write it first.
                let earlier = std::mem::take(&mut self.output);
                self.write_log(&earlier);
                self.output = earlier;
            }
        }
        self.write_log(bytes);
        self.output.extend_from_slice(bytes);
        let excess = self.output.len().saturating_sub(MAX_BUFFER_BYTES);
        if excess > 0 {
            self.output.drain(..excess);
            self.dropped += excess;
        }
    }

    fn write_log(&mut self, bytes: &[u8]) {
        let Some(log) = &mut self.log else { return };
        if log.truncated {
            return;
        }
        let room = MAX_LOG_BYTES.saturating_sub(log.written);
        let n = bytes.len().min(room);
        if n > 0 && log.file.write_all(&bytes[..n]).is_err() {
            log.truncated = true;
            return;
        }
        log.written += n;
        if n < bytes.len() {
            log.truncated = true;
        }
    }

    /// The status, and the output since the last read (its newest part if
    /// there is too much).
    fn format_output(&mut self, id: &str, started: Instant) -> String {
        let end = self.dropped + self.output.len();
        let from = self.read.max(self.dropped);
        let mut skipped = from - self.read;
        let new = String::from_utf8_lossy(&self.output[from - self.dropped..]).into_owned();
        self.read = end;
        let mut cut = new.len().saturating_sub(MAX_OUTPUT_BYTES);
        while !new.is_char_boundary(cut) {
            cut += 1;
        }
        skipped += cut;
        let status = match self.status {
            Status::Stopping(_) => "stopping".into(),
            Status::Running => format!("running for {}s", started.elapsed().as_secs()),
            Status::Exited(Some(code)) => format!("exited with code {code}"),
            Status::Exited(None) => "ended by a signal".to_string(),
            Status::TimedOut => "timed out".to_string(),
            Status::Killed => "killed".to_string(),
        };
        let log = self
            .log
            .as_ref()
            .map(|log| (log.path.clone(), log.truncated));
        let mut text = format!("[{id}: {status}]\n");
        if skipped > 0 {
            match log {
                Some((path, truncated)) => text.push_str(&format!(
                    "... [{skipped} earlier bytes not shown; full log{}: {}]\n",
                    if truncated { " (truncated)" } else { "" },
                    path.display()
                )),
                None => text.push_str(&format!("... [{skipped} earlier bytes not shown]\n")),
            }
        }
        match &new[cut..] {
            "" => text.push_str("(no new output)"),
            rest => text.push_str(rest),
        }
        text
    }
}

/// `$TMPDIR/harness-<uid>/shell-logs`, readable by its owner only.
fn log_dir() -> std::io::Result<PathBuf> {
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let dir = std::env::temp_dir()
        .join(format!("harness-{uid}"))
        .join("shell-logs");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            dir.parent().unwrap_or(&dir),
            std::fs::Permissions::from_mode(0o700),
        );
    }
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| remove_older(&dir, LOG_KEPT_FOR));
    Ok(dir)
}

/// Removes the files in `dir` not changed for `age`.
fn remove_older(dir: &std::path::Path, age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok());
        if old.is_some_and(|elapsed| elapsed > age) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A new log file, created readable by its owner only.
fn create_log() -> std::io::Result<(std::fs::File, PathBuf)> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let name = format!(
        "{}-{}.log",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let path = log_dir()?.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok((options.open(&path)?, path))
}

fn shells() -> Result<Arc<Shells>, ToolOutput> {
    current().ok_or_else(|| ToolOutput::error("Background commands only run within a conversation"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellInput {
    shell_id: String,
}

fn shell_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {"shell_id": {"type": "string", "description": description}},
        "required": ["shell_id"],
        "additionalProperties": false
    })
}

/// `bash_output`: what a background command printed since the last look.
pub struct BashOutputTool;

#[async_trait]
impl Tool for BashOutputTool {
    fn name(&self) -> &str {
        "bash_output"
    }

    fn description(&self) -> &str {
        "Read what a background Bash or SSH command printed since the \
         last bash_output call for it, stdout and stderr together, with its status: running, or \
         its exit code. Only the newest 30000 bytes of new output are returned."
    }

    fn input_schema(&self) -> Value {
        shell_schema("The shell id bash returned, e.g. shell_1.")
    }

    fn normalize_input(&self, input: &mut Map<String, Value>) {
        super::rename(input, "bash_id", "shell_id");
    }

    /// It only reads what a command printed.
    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: ShellInput = parse_input!(input);
        let shells = match shells() {
            Ok(s) => s,
            Err(e) => return e,
        };
        match shells.get(&input.shell_id) {
            Ok(shell) => {
                // Status and output are read under one lock: acknowledge
                // exactly when this read saw the terminal state, so the
                // completion notification is neither lost nor duplicated.
                let (output, finished) = shell.take_output();
                if finished {
                    shells.acknowledge(&shell.id);
                }
                ToolOutput::ok(output)
            }
            Err(e) => ToolOutput::error(e),
        }
    }
}

/// `kill_shell`: stops a background command and what it started.
pub struct KillShellTool;

#[async_trait]
impl Tool for KillShellTool {
    fn name(&self) -> &str {
        "kill_shell"
    }

    fn description(&self) -> &str {
        "Stop a background Bash or SSH command, and the processes it \
         started. Its output stays readable with bash_output."
    }

    fn input_schema(&self) -> Value {
        shell_schema("The shell id of the command to stop.")
    }

    /// It only stops commands its own conversation started, which an agent
    /// without `bash` has none of.
    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: ShellInput = parse_input!(input);
        let shells = match shells() {
            Ok(s) => s,
            Err(e) => return e,
        };
        let shell = match shells.get(&input.shell_id) {
            Ok(shell) => shell,
            Err(e) => return ToolOutput::error(e),
        };
        let stopped = shell.kill(None);
        shell.finished().await;
        match stopped {
            true => ToolOutput::ok(format!("Killed {}", shell.id)),
            false => ToolOutput::ok(format!("{} had already ended", shell.id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ShellState {
        ShellState {
            output: Vec::new(),
            dropped: 0,
            read: 0,
            status: Status::Running,
            log: None,
            log_failed: false,
        }
    }

    #[test]
    fn large_output_keeps_a_full_log_and_each_read_advances_once() {
        let mut state = state();
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..20 {
            state.push(&chunk);
        }
        assert_eq!(state.output.len(), MAX_BUFFER_BYTES);
        assert!(state.dropped > 0);
        let log = state
            .log
            .as_ref()
            .expect("a log file once the window drops bytes");
        let path = log.path.clone();
        assert_eq!(
            std::fs::metadata(&path).unwrap().len() as usize,
            20 * 64 * 1024
        );

        let first = state.format_output("shell_1", Instant::now());
        assert!(first.contains("earlier bytes not shown"));
        assert!(first.contains(&path.display().to_string()));
        let second = state.format_output("shell_1", Instant::now());
        assert!(second.contains("(no new output)"));
        assert!(!second.contains("earlier bytes"));

        state.status = Status::Exited(Some(0));
        let done = state.format_output("shell_1", Instant::now());
        assert!(done.contains("exited with code 0"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn small_output_stays_in_memory_without_a_log() {
        let mut state = state();
        state.push(b"hello\n");
        assert!(state.log.is_none());
        let text = state.format_output("shell_1", Instant::now());
        assert!(text.contains("running for"));
        assert!(text.contains("hello\n"));
        let again = state.format_output("shell_1", Instant::now());
        assert!(again.contains("(no new output)"));
    }
}
