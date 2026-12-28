//! A single process lifetime for Bash and SSH. A caller may collect a final
//! exit or yield a handle with an output snapshot. No respawn, new timeout,
//! or gap in process-group, sandbox or workspace ownership at handoff.

use std::os::fd::AsRawFd;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::{Instant as Deadline, timeout_at};

use crate::security::sandbox;
use crate::tools::{
    KillGroup, ToolOutput,
    scheduling::Guard,
    shells::{Kind, Shells},
    spill::{self, Capture},
};

pub(crate) const PIPE_GRACE: Duration = Duration::from_millis(200);
const MAX_OUTPUT_BYTES: usize = 24_000;
pub(crate) type WaitResult = Result<std::io::Result<ExitStatus>, tokio::time::error::Elapsed>;

pub(crate) struct Process {
    // Field drop order matters on abort, including before the first poll.
    group: KillGroup,
    control: Option<tokio::process::ChildStdin>,
    child: Option<Child>,
    _sandbox: Option<sandbox::Guard>,
    execution: Option<Guard>,
    pub(crate) started: Instant,
    deadline: Option<Deadline>,
}

pub(crate) enum Outcome {
    Exit(WaitResult, String, String),
    Background(ToolOutput),
}

impl Process {
    pub(crate) fn new(
        child: Child,
        sandbox: Option<sandbox::Guard>,
        execution: Guard,
        timeout: Option<u64>,
    ) -> Self {
        let started = Instant::now();
        Self {
            group: KillGroup(child.id()),
            control: None,
            child: Some(child),
            _sandbox: sandbox,
            execution: Some(execution),
            started,
            deadline: timeout.map(|ms| Deadline::from_std(started) + Duration::from_millis(ms)),
        }
    }

    pub(crate) fn supervised(
        child: Child,
        control: tokio::process::ChildStdin,
        sandbox: Option<sandbox::Guard>,
        execution: Guard,
        timeout: Option<u64>,
    ) -> Self {
        let mut process = Self::new(child, sandbox, execution, timeout);
        process.control = Some(control);
        process
    }

    fn signal_stop(&self, pid: u32) {
        if let Some(control) = &self.control {
            // SAFETY: the private pipe is owned and open. It carries only a
            // single cancellation byte after the gate has been consumed.
            unsafe {
                libc::write(control.as_raw_fd(), b"S".as_ptr().cast(), 1);
            }
        } else {
            drop(KillGroup(Some(pid)));
        }
    }

    pub(crate) fn child(&mut self) -> &mut Child {
        self.child.as_mut().unwrap()
    }

    pub(crate) fn background(&mut self, id: String) {
        self.execution.as_mut().unwrap().held_in_background(id);
    }

    /// SIGKILL is asynchronous. Keep both guards until the process has
    /// actually exited. Dropping this future still transfers it to a reaper.
    pub(crate) async fn terminate(&mut self) {
        if let Some(pid) = self.group.0 {
            self.signal_stop(pid);
            let _ = self.child().wait().await;
            self.group.0 = None;
        }
    }

    pub(crate) async fn wait(&mut self) -> WaitResult {
        let status = match self.deadline {
            Some(end) => timeout_at(end, self.child().wait()).await,
            None => Ok(self.child().wait().await),
        };
        if matches!(status, Ok(Ok(_))) {
            // The command may deliberately have started a detached job.
            self.group.0 = None;
        }
        status
    }

    /// Run once, returning either a final result or a continuation. A direct
    /// user command without a process table always waits for the final result.
    ///
    /// Until a slot is granted and adopted, `self` stays owned by this future:
    /// dropping it while waiting for capacity (yield time or a steer) drops
    /// `Process`, which kills the process group and releases the sandbox and
    /// resource guard. No await sits between the handoff resolving and
    /// `adopt`, so a granted permit is never dropped on the floor.
    pub(crate) async fn collect(
        mut self,
        command: &str,
        labels: (&'static str, &'static str),
        shells: Option<&Shells>,
        yield_ms: Option<u64>,
    ) -> Outcome {
        let (mut stdout, mut stderr) = (self.child().stdout.take(), self.child().stderr.take());
        let (mut out, mut err) = (
            Capture::new(labels.0, MAX_OUTPUT_BYTES),
            Capture::new(labels.1, MAX_OUTPUT_BYTES),
        );
        let exit = {
            let mut handoff = std::pin::pin!(reserve(shells, yield_ms));
            let mut waiting = std::pin::pin!(self.wait());
            // Only select on cancellation-safe reads. Once a pipe gave us
            // bytes we must commit that chunk, including any spill to disk,
            // before handing off the pipe to the background watcher.
            let (mut obuf, mut ebuf) = (vec![0; 8192], vec![0; 8192]);
            loop {
                tokio::select! {
                    biased;
                    status = &mut waiting => {
                        break Ok(status);
                    }
                    _ = super::cancelled() => {
                        super::skipped();
                        break Ok(Ok(Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled by the user"))));
                    }
                    slot = &mut handoff => break Err(slot),
                    chunk = async {
                        tokio::select! {
                            n = read(&mut stdout, &mut obuf) => (true, n),
                            n = read(&mut stderr, &mut ebuf) => (false, n),
                        }
                    } => match chunk {
                        (true, n) => out.push(&obuf[..n]).await,
                        (false, n) => err.push(&ebuf[..n]).await,
                    },
                }
            }
        };
        // Transfer ownership before flushing potentially large spill files.
        let result = match exit {
            Ok(status) => {
                if !matches!(status, Ok(Ok(_))) {
                    self.terminate().await;
                }
                let drain = async {
                    tokio::join!(
                        fill(&mut out, stdout.as_mut()),
                        fill(&mut err, stderr.as_mut())
                    )
                };
                let _ = tokio::time::timeout(PIPE_GRACE, drain).await;
                if let Ok(Ok(exit)) = &status
                    && let Some(ticket) = super::ticket()
                {
                    ticket.exit_code(exit.code());
                }
                drop(self);
                Ok(status)
            }
            Err((manager, permit, cause)) => {
                self.child().stdout = stdout;
                self.child().stderr = stderr;
                let elapsed = self.started.elapsed().as_secs();
                let id = manager.adopt(command, Kind::Task, self, permit);
                Err((id, elapsed, cause))
            }
        };
        let stderr = if err.is_empty() {
            String::new()
        } else {
            err.text().await
        };
        let stdout = out.text().await;
        match result {
            Ok(status) => Outcome::Exit(status, stdout, stderr),
            Err((id, elapsed, cause)) => {
                let text = joined(&stdout, &stderr);
                let text = if text.is_empty() { "(none)" } else { &text };
                let note = format!(
                    "After {elapsed}s this command was moved to the background as {id} because {cause}. \
                     Its original timeout and resource guard remain in effect. Do not run it again. \
                     You will be told when it exits. Use bash_output for further output or wait_tasks for completion. \
                     Output so far:\n{text}"
                );
                Outcome::Background(if spill::for_script() {
                    ToolOutput::error(note)
                } else {
                    ToolOutput::ok(note)
                })
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // A hard stop drops the foreground future synchronously. Signal
        // now and let a reaper own the lease while the kernel exits it.
        if let Some(pid) = self.group.0.take() {
            self.signal_stop(pid);
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let mut child = self.child.take().unwrap();
                let guards = (self.execution.take(), self._sandbox.take());
                rt.spawn(async move {
                    let _ = child.wait().await;
                    drop(guards);
                });
            }
        }
    }
}

async fn reserve(
    shells: Option<&Shells>,
    yield_ms: Option<u64>,
) -> (&Shells, OwnedSemaphorePermit, &'static str) {
    let Some(shells) = shells else {
        return std::future::pending().await;
    };
    let yield_at = async {
        match yield_ms {
            Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(yield_at);
    loop {
        let id = tokio::select! {
            id = super::yield_requested() => Some(id),
            _ = &mut yield_at => None,
        };
        super::phase(super::Phase::Capacity);
        if let Some(id) = id {
            // Withdrawal while full revokes the handoff, not the command: the
            // command keeps running in the foreground. Dropping this future
            // (a hard stop) instead drops `Process` in `collect`, killing it.
            tokio::select! {
                biased;
                _ = shells.inbox.removed(id) => super::phase(super::Phase::Running),
                slot = shells.reserve() => {
                    // The message may have been withdrawn just as a slot freed;
                    // release the slot and keep waiting rather than hand off.
                    if shells.inbox.waiting(id) {
                        return (shells, slot, "a message is waiting");
                    }
                    drop(slot);
                    super::phase(super::Phase::Running);
                }
            }
        } else {
            // A hard stop here drops `Process` (process group killed, guards
            // released); a cancelled `reserve` returns no semaphore permit.
            return (
                shells,
                shells.reserve().await,
                "the requested yield time elapsed",
            );
        }
    }
}

async fn read(stream: &mut Option<impl AsyncRead + Unpin>, buf: &mut [u8]) -> usize {
    if let Some(pipe) = stream {
        match pipe.read(buf).await {
            Ok(0) | Err(_) => *stream = None,
            Ok(n) => return n,
        }
    }
    std::future::pending().await
}

async fn fill(capture: &mut Capture, stream: Option<impl AsyncRead + Unpin>) {
    let Some(mut stream) = stream else { return };
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => capture.push(&buf[..n]).await,
        }
    }
}

/// Both streams as the model is shown them.
pub(crate) fn joined(stdout: &str, stderr: &str) -> String {
    if stderr.is_empty() {
        return stdout.into();
    }
    let newline = if stdout.is_empty() || stdout.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{stdout}{newline}[stderr]\n{stderr}")
}
