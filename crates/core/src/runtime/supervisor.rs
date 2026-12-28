//! Local Bash supervision across an unclean server exit. Only the original
//! parent of the actual command ever signals its process group. The server
//! controls that parent through a private pipe, then a per-run stop marker.
//! No command, environment or credential is written to the task journal.
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::oneshot;

use super::process::{PIPE_GRACE, Process};
use crate::security::sandbox;
use crate::tools::{
    KillGroup,
    scheduling::{self, Guard, Lease},
};

const LIMIT: u64 = 64 << 20;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);
const INSPECT: Duration = Duration::from_millis(100);

#[derive(Serialize, Deserialize)]
pub struct ProcessRecord {
    pid: u32,
    nonce: String,
    fingerprint: String,
    pub(crate) lease: Lease,
    pub(crate) deadline_ms: Option<u64>,
    pub(crate) service: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Exit {
    Exited(Option<i32>),
    Cancelled,
    TimedOut,
    Interrupted,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    nonce: String,
    exit: Exit,
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("t_")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn root() -> Result<PathBuf> {
    Ok(crate::util::harness_home()
        .context("missing home directory")?
        .join("runtime-processes"))
}

fn private(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    // SAFETY: geteuid has no preconditions.
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "invalid runtime process directory"
    );
    Ok(())
}

fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn open(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "invalid process file"
    );
    Ok(file)
}

fn directory(id: &str) -> Result<PathBuf> {
    ensure!(valid_id(id), "invalid task id");
    let root = root()?;
    private(&root)?;
    let dir = root.join(id);
    private(&dir)?;
    Ok(dir)
}

pub(crate) fn sweep() {
    let Ok(root) = root() else { return };
    if private(&root).is_err() {
        return;
    }
    let Ok(entries) = root.read_dir() else { return };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(dir) = directory(&name) else { continue };
        if !dir
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|m| m.elapsed().is_ok_and(|e| e > RETENTION))
        {
            continue;
        }
        if let Ok(lock) = open(&dir.join("owner"))
            && lock.try_lock().is_ok()
        {
            for name in ["exit", "stop", "output", "owner"] {
                let _ = fs::remove_file(dir.join(name));
            }
            let _ = fs::remove_dir(dir);
        }
    }
}

/// The unique argv nonce, launch time, group and uid must all still agree.
/// Read only the manager process, whose argv never contains user input.
fn fingerprint(pid: u32, id: &str, nonce: &str) -> Result<String> {
    ensure!(
        pid > 1 && i32::try_from(pid).is_ok() && valid_id(id) && nonce.len() == 32,
        "invalid process identity"
    );
    let output = std::process::Command::new("/bin/ps")
        .env_clear()
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args([
            "-ww",
            "-p",
            &pid.to_string(),
            "-o",
            "uid=,pgid=,lstart=,command=",
        ])
        .output()?;
    let line = std::str::from_utf8(&output.stdout)?.trim();
    let mut parts = line.split_ascii_whitespace();
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        output.status.success()
            && parts.next().and_then(|s| s.parse().ok()) == Some(uid)
            && parts.next().and_then(|s| s.parse().ok()) == Some(pid)
            && line.ends_with(&format!(" --runtime-supervisor {id} {nonce}")),
        "cannot verify the local process"
    );
    Ok(format!("{:x}", Sha256::digest(line.as_bytes())))
}

/// These are the already prepared OS arguments, including sandbox-exec or
/// bwrap and its exact profile. Transfer them only through the child's stdin.
#[derive(Serialize, Deserialize)]
struct Launch {
    program: Vec<u8>,
    args: Vec<Vec<u8>>,
    env: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    sandboxed: bool,
    timeout_ms: Option<u64>,
}

impl Launch {
    fn from_command(command: &Command, sandboxed: bool, timeout_ms: Option<u64>) -> Self {
        let command = command.as_std();
        let bytes = |s: &OsStr| s.as_bytes().to_owned();
        Self {
            program: bytes(command.get_program()),
            args: command.get_args().map(bytes).collect(),
            env: command
                .get_envs()
                .map(|(name, value)| (bytes(name), value.map(bytes)))
                .collect(),
            sandboxed,
            timeout_ms,
        }
    }

    fn command(self) -> Command {
        let mut cmd = Command::new(OsString::from_vec(self.program));
        cmd.args(self.args.into_iter().map(OsString::from_vec));
        for (key, value) in self.env {
            let key = OsString::from_vec(key);
            if let Some(value) = value {
                cmd.env(key, OsString::from_vec(value));
            } else {
                cmd.env_remove(key);
            }
        }
        if self.sandboxed {
            // SAFETY: same async-signal-safe setup as Sandbox::command.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        } else {
            cmd.process_group(0);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }
}

pub(crate) async fn spawn(
    command: Command,
    sandbox: Option<sandbox::Guard>,
    execution: Guard,
    timeout: Option<u64>,
    service: bool,
) -> Result<Process> {
    let ticket = super::ticket().context("missing process ticket")?;
    let id = ticket.id();
    let nonce = crate::util::random_token();
    let lease = execution.lease().context("missing process lease")?;
    let mut launch =
        serde_json::to_vec(&Launch::from_command(&command, sandbox.is_some(), timeout))?;
    launch.push(b'\n');
    let mut builder = Command::new(std::env::current_exe()?);
    // Dropping the server runtime must leave the supervisor alive long
    // enough to read a stop byte and reap its own child on clean shutdown.
    builder
        .args(["--runtime-supervisor", id, &nonce])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = builder.spawn()?;
    let pid = child.id().context("missing supervisor pid")?;
    let mut pipe = child.stdin.take().context("missing launch pipe")?;
    let stdout = child.stdout.as_mut().context("missing supervisor pipe")?;
    let ready = tokio::time::timeout(Duration::from_secs(5), stdout.read_u8()).await??;
    ensure!(ready == 1, "local supervisor failed to start");
    let parent_id = id.to_owned();
    let parent_nonce = nonce.clone();
    let identity =
        tokio::task::spawn_blocking(move || fingerprint(pid, &parent_id, &parent_nonce)).await??;
    let deadline_ms = timeout.map(|ms| super::now_ms().saturating_add(ms));
    ticket
        .persist_process(ProcessRecord {
            pid,
            nonce,
            fingerprint: identity,
            lease,
            deadline_ms,
            service,
        })
        .await?;
    // A partial JSON frame without the delimiter never launches anything.
    // Once the delimiter has crossed, the control pipe and leases move into
    // the Process in this same poll. No await separates those operations.
    pipe.write_all(&launch).await?;
    Ok(Process::supervised(
        child, pipe, sandbox, execution, timeout,
    ))
}

struct Output {
    file: File,
    bytes: u64,
}

async fn forward(
    mut source: impl AsyncRead + Unpin,
    mut target: impl AsyncWrite + Unpin,
    log: Arc<Mutex<Output>>,
) {
    let mut connected = true;
    let mut buf = [0; 8192];
    while let Ok(n) = source.read(&mut buf).await {
        if n == 0 {
            break;
        }
        {
            let mut log = log.lock().unwrap();
            let keep = n.min((LIMIT - log.bytes) as usize);
            if keep > 0 && log.file.write_all(&buf[..keep]).is_ok() {
                log.bytes += keep as u64;
            }
        }
        // A closed server pipe must not cause SIGPIPE in the original job.
        if connected
            && (target.write_all(&buf[..n]).await.is_err() || target.flush().await.is_err())
        {
            connected = false;
        }
    }
    if connected {
        let _ = target.flush().await;
    }
}

async fn stop_signal(detached: oneshot::Receiver<bool>, dir: &Path, nonce: &str) {
    if detached.await.unwrap_or(false) {
        return;
    }
    loop {
        if let Ok(file) = open(&dir.join("stop")) {
            let mut marker = String::new();
            if file.take(64).read_to_string(&mut marker).is_ok() && marker == nonce {
                return;
            }
        }
        tokio::time::sleep(INSPECT).await;
    }
}

async fn execute(
    launch: Launch,
    dir: &Path,
    nonce: &str,
    output: File,
    control: oneshot::Receiver<bool>,
) -> Result<Exit> {
    let timeout = launch.timeout_ms;
    let mut child = launch.command().spawn()?;
    let mut group = KillGroup(child.id());
    let log = Arc::new(Mutex::new(Output {
        file: output,
        bytes: 0,
    }));
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let mut streams = std::pin::pin!(async {
        tokio::join!(
            forward(stdout, tokio::io::stdout(), log.clone()),
            forward(stderr, tokio::io::stderr(), log)
        );
    });
    let mut drained = false;
    let deadline = async {
        match timeout {
            Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
            None => std::future::pending().await,
        }
    };
    let stop = stop_signal(control, dir, nonce);
    tokio::pin!(deadline, stop);
    let exit = loop {
        tokio::select! {
            biased;
            status = child.wait() => {
                let status = status?;
                group.0 = None;
                break Exit::Exited(status.code());
            }
            _ = &mut stop => break Exit::Cancelled,
            _ = &mut deadline => break Exit::TimedOut,
            _ = &mut streams, if !drained => drained = true,
        }
    };
    if group.0.is_some() {
        drop(group);
        child.wait().await?;
    }
    if !drained {
        let _ = tokio::time::timeout(PIPE_GRACE, streams).await;
    }
    Ok(exit)
}

/// Internal entry point. No settings, hooks, profile or tools are loaded
/// a second time. In particular the sandboxed program cannot replace its
/// parent's command or submit a different process id to be killed.
pub fn run() -> Result<ExitCode> {
    let mut args = std::env::args().skip(2);
    let id = args.next().context("missing task id")?;
    let nonce = args.next().context("missing run id")?;
    ensure!(
        valid_id(&id) && nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid run"
    );
    let root = root()?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    private(&root)?;
    let dir = root.join(id);
    DirBuilder::new().mode(0o700).create(&dir)?;
    let lock = create(&dir.join("owner"))?;
    lock.try_lock()?;
    let log = create(&dir.join("output"))?;
    io::stdout().write_all(&[1])?;
    io::stdout().flush()?;
    let mut line = Vec::new();
    io::stdin().lock().read_until(b'\n', &mut line)?;
    ensure!(line.last() == Some(&b'\n'), "incomplete launch frame");
    let launch: Launch = serde_json::from_slice(&line)?;
    drop(line);
    let (control, detached) = oneshot::channel();
    std::thread::spawn(move || {
        let mut byte = [0];
        let cancel = io::stdin().read_exact(&mut byte).is_ok() && byte[0] == b'S';
        let _ = control.send(cancel);
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let exit = runtime
        .block_on(execute(launch, &dir, &nonce, log, detached))
        .unwrap_or_else(|e| {
            eprintln!("Failed to run command: {e:#}");
            Exit::Exited(Some(127))
        });
    serde_json::to_writer(create(&dir.join("exit"))?, &Receipt { nonce, exit })?;
    runtime.shutdown_timeout(PIPE_GRACE);
    drop(lock);
    match exit {
        Exit::Exited(Some(code)) => Ok(ExitCode::from(code as u8)),
        Exit::Exited(None) => {
            // Expose signal termination through the usual child status API.
            // SAFETY: this sends SIGKILL to the current process only.
            unsafe { libc::raise(libc::SIGKILL) };
            Ok(ExitCode::FAILURE)
        }
        Exit::TimedOut => Ok(ExitCode::from(124)),
        _ => Ok(ExitCode::FAILURE),
    }
}

#[derive(Serialize)]
pub struct OutputWindow {
    pub text: String,
    pub offset: u64,
    pub end: u64,
    pub truncated: bool,
}

pub(crate) fn tail(id: &str) -> Result<OutputWindow> {
    let mut file = open(&directory(id)?.join("output"))?;
    let end = file.metadata()?.len().min(LIMIT);
    let offset = end.saturating_sub(30_000);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(end - offset).read_to_end(&mut bytes)?;
    Ok(OutputWindow {
        text: String::from_utf8_lossy(&bytes).into_owned(),
        offset,
        end,
        truncated: end == LIMIT || offset > 0,
    })
}

pub(crate) struct Monitor {
    dir: PathBuf,
    nonce: String,
    owner: File,
    output: File,
    lease: Guard,
}

impl Monitor {
    pub(crate) fn verify(view: &super::TaskView, record: ProcessRecord) -> Result<Self> {
        let dir = directory(view.id())?;
        let owner = open(&dir.join("owner"))?;
        let output = open(&dir.join("output"))?;
        match owner.try_lock() {
            Err(TryLockError::WouldBlock) => {
                ensure!(
                    fingerprint(record.pid, view.id(), &record.nonce)? == record.fingerprint,
                    "process identity changed"
                );
            }
            Ok(()) => {
                // The process exited in the interval between backend runs.
                read_exit(&dir, &record.nonce)?;
            }
            Err(error) => return Err(error.into()),
        }
        let requester = scheduling::Requester {
            owner: "recovered bash".into(),
            session: Some(view.descriptor.session_id.clone()),
            runtime_task: Some(view.id().to_owned()),
            agent: view.descriptor.agent_id.clone(),
            ..Default::default()
        };
        let handle = view.handle.clone().unwrap_or_else(|| view.id().to_owned());
        let lease = scheduling::restore(record.lease, requester, handle);
        Ok(Self {
            dir,
            nonce: record.nonce,
            owner,
            output,
            lease,
        })
    }

    // Only the supervisor with this nonce will act on the marker. The
    // recovered server never signals a pid read from a saved session.
    fn stop(&self) -> Result<()> {
        let path = self.dir.join("stop");
        match create(&path) {
            Ok(mut file) => file.write_all(self.nonce.as_bytes())?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let mut marker = String::new();
                open(&path)?.take(64).read_to_string(&mut marker)?;
                ensure!(marker == self.nonce, "invalid process stop marker");
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    fn pump(&mut self, shell: &crate::tools::shells::Adopted) {
        let mut buf = [0; 8192];
        while let Ok(n) = self.output.read(&mut buf) {
            if n == 0 {
                break;
            }
            shell.push(&buf[..n]);
        }
    }

    pub(crate) async fn watch(
        mut self,
        ticket: super::Ticket,
        mut receiver: oneshot::Receiver<crate::tools::shells::Adopted>,
    ) {
        let mut attached = None;
        let mut stopping = false;
        let exit = loop {
            if let Some(shell) = &attached {
                self.pump(shell);
            }
            match self.owner.try_lock() {
                Ok(()) => break read_exit(&self.dir, &self.nonce).unwrap_or(Exit::Interrupted),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => {
                    eprintln!("could not check process lease: {e}");
                }
            }
            tokio::select! {
                Ok(shell) = &mut receiver, if attached.is_none() => {
                    self.lease.held_in_background(shell.id().to_owned());
                    attached = Some(shell);
                }
                _ = ticket.cancelled(), if !stopping => {
                    if let Err(error) = self.stop() { eprintln!("could not request process cancellation: {error:#}"); }
                    stopping = true;
                }
                _ = tokio::time::sleep(INSPECT) => {}
            }
        };
        // A concurrent adoption either won the journal lock and already
        // supplied its output sink, or will see a closed adoption window.
        if attached.is_none() {
            ticket.close_adoption();
            attached = receiver.try_recv().ok();
        }
        if let Some(shell) = &attached {
            self.pump(shell);
        }
        drop(self);
        if let Some(shell) = attached {
            shell.finish(exit);
        } else {
            let (state, code) = exit.outcome();
            ticket.finish(state, code);
        }
        if let Err(error) = ticket.flush().await {
            eprintln!("failed to save recovered process exit: {error:#}");
        }
    }
}

impl Exit {
    pub(crate) fn outcome(self) -> (super::TaskState, Option<i32>) {
        use super::TaskState;
        match self {
            Self::Exited(Some(0)) => (TaskState::Completed, Some(0)),
            Self::Exited(code) => (TaskState::Failed, code),
            Self::Cancelled => (TaskState::Cancelled, None),
            Self::TimedOut => (TaskState::Failed, None),
            Self::Interrupted => (TaskState::Interrupted, None),
        }
    }
}

fn read_exit(dir: &Path, nonce: &str) -> Result<Exit> {
    let receipt: Receipt = serde_json::from_reader(open(&dir.join("exit"))?.take(4096))?;
    ensure!(
        receipt.nonce == nonce,
        "process exit does not match the expected run"
    );
    Ok(receipt.exit)
}
