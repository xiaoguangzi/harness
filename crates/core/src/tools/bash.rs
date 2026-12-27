use std::collections::BTreeSet;
use std::path::PathBuf;
use std::pin::pin;
use std::process::Stdio;
use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

use super::spill::Capture;
use super::{Tool, ToolOutput, parse_input};
use crate::security::sandbox;

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub(super) const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_BYTES: usize = 24_000;
/// How long to keep reading output once bash has exited.
pub(super) const PIPE_GRACE: Duration = Duration::from_millis(200);

// The agent scopes this state to one turn, including concurrent Code Mode
// calls. Direct user commands and independent agents never share it.
#[derive(Default)]
pub(crate) struct CommandWatch {
    failures: std::collections::HashMap<(PathBuf, String), (u32, std::time::Instant)>,
    round: CommandStats,
}

#[derive(Default, serde::Serialize)]
pub(crate) struct CommandStats {
    pub slow: u32,
    pub timeouts: u32,
    pub skipped: u32,
    pub longest_ms: u64,
}

tokio::task_local! {
    pub(crate) static COMMAND_WATCH: std::cell::RefCell<CommandWatch>;
}

pub(crate) fn round_stats(reset: bool) -> CommandStats {
    COMMAND_WATCH
        .try_with(|state| {
            let mut state = state.borrow_mut();
            if reset {
                state.failures.clear();
            }
            std::mem::take(&mut state.round)
        })
        .unwrap_or_default()
}

async fn monitored(command: &str, limit: u64, execution: super::scheduling::Guard) -> ToolOutput {
    let key = (super::workdir::get(), command.trim().to_owned());
    let skip = COMMAND_WATCH
        .try_with(|state| {
            let mut state = state.borrow_mut();
            let blocked = state
                .failures
                .get(&key)
                .is_some_and(|(count, at)| *count >= 2 && at.elapsed() < Duration::from_secs(300));
            if blocked {
                state.round.skipped += 1;
            }
            blocked
        })
        .unwrap_or(false);
    if skip {
        return ToolOutput::error(
            "Skipped: this foreground command already timed out twice. Inspect logs or locks, isolate the failing case, or report the blocker. Do not retry with a longer timeout.",
        );
    }
    let start = std::time::Instant::now();
    let mut timed_out = false;
    let mut result = run_command(
        command,
        limit,
        &mut timed_out,
        execution,
        super::shells::current(),
    )
    .await;
    let elapsed = start.elapsed().as_millis() as u64;
    let _ = COMMAND_WATCH.try_with(|state| {
        let mut state = state.borrow_mut();
        state.round.longest_ms = state.round.longest_ms.max(elapsed);
        if elapsed >= 30_000 {
            state.round.slow += 1;
        }
        if timed_out {
            state.round.timeouts += 1;
            let entry = state.failures.entry(key).or_insert((0, start));
            *entry = (entry.0 + 1, std::time::Instant::now());
        } else {
            state.failures.remove(&key);
        }
    });
    if timed_out {
        result.content.push_str("\nInspect the last progress line and any lock contention. Narrow the command before retrying; avoid hiding live output behind a tail pipeline.");
    }
    result
}

/// Runs a command with `bash -c` in the harness working directory, in the
/// sandbox when it is on.
pub struct BashTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    command: String,
    timeout_ms: Option<u64>,
    #[serde(default)]
    run_in_background: bool,
    #[serde(default)]
    background_kind: super::shells::Kind,
    resource: Option<String>,
}

#[async_trait]
impl Tool for BashTool {
    // The command owns its guard even after this call returns a shell ID.
    fn access(&self, _input: &Value) -> super::scheduling::Access {
        super::scheduling::Access::Concurrent
    }

    /// Claude Code's `timeout` is in milliseconds too; its `description`
    /// only labels the call.
    fn normalize_input(&self, input: &mut Map<String, Value>) {
        super::rename(input, "timeout", "timeout_ms");
        input.remove("description");
    }

    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Run `bash -c` for builds, tests, git, formatters, generators and other real commands. Each call starts \
         fresh in the working directory. Prefer the file tools (also through `code`) for reading and searching \
         files. Use edit/write for tracked changes (shell writes are outside rewind). Returns stdout, \
         stderr and exit code. Output over 24000 bytes is shortened and saved in full to a file.\n\n\
         Background commands return a shell id and hold their resource until exit. Conflicting calls time out \
         after a minute. Use bash_output for logs, wait_tasks for required results and kill_shell to stop. \
         Check service readiness and stop services when no longer needed."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The shell command to run."
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Timeout in milliseconds (default 120000, max 600000); not for background commands."
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Run the command in the background and return its shell id at once (default false)."
                },
                "background_kind": {
                    "type": "string", "enum": ["task", "service"],
                    "description": "Default task: finite work whose result must be collected. Use service for a dev server or watcher that should keep running without holding task completion. Only for background commands."
                },
                "resource": {
                    "type": "string",
                    "description": "Default workspace: serialize commands and unknown mutations. Declare an independent resource (e.g. host:aliyun or service:web) only when it can safely overlap workspace work. Commands on the same resource serialize, including in the background. Services require an explicit resource."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    async fn run(&self, input: Value) -> ToolOutput {
        super::snapshot::wait().await;
        let mut out = execute(input).await;
        if let Some(failure) = super::snapshot::take_failure() {
            out.content.push_str(&format!("\n\n{failure}"));
        }
        out
    }
}

async fn execute(input: Value) -> ToolOutput {
    let input: Input = parse_input!(input);
    let access = match input.resource.as_deref() {
        None if input.run_in_background
            && input.background_kind == super::shells::Kind::Service =>
        {
            return ToolOutput::error(
                "A background service needs an explicit resource, e.g. service:web, so it does not lock all workspace commands indefinitely",
            );
        }
        None if !input.run_in_background && is_read_only_command(&input.command) => {
            super::scheduling::Access::WorkspaceRead
        }
        None | Some("workspace") => super::scheduling::Access::Workspace,
        Some(key)
            if key.trim().is_empty()
                || key.trim() != key
                || key.len() > 200
                || key.starts_with("file:") =>
        {
            return ToolOutput::error(
                "resource must be a nonempty name up to 200 bytes without surrounding whitespace; file: is reserved",
            );
        }
        Some(key) => super::scheduling::Access::Resource(key.trim().to_string()),
    };
    if input.run_in_background {
        let Some(shells) = super::shells::current() else {
            return ToolOutput::error("Background commands only run within a conversation");
        };
        let guard = match super::scheduling::acquire(access).await {
            Ok(guard) => guard,
            Err(held) => return ToolOutput::error(held),
        };
        return match shells.start(&input.command, input.background_kind, guard) {
            Ok(id) => ToolOutput::ok(format!(
                "Started in the background as {id}. Read its output with bash_output, and stop it with \
                 kill_shell. Continue independent work; use wait_tasks when you need its result. \
                 Otherwise you will be told when it exits. Don't poll it in a loop."
            )),
            Err(e) => ToolOutput::error(e),
        };
    }
    let execution = match super::scheduling::acquire(access).await {
        Ok(guard) => guard,
        Err(held) => return ToolOutput::error(held),
    };
    monitored(&input.command, timeout(input.timeout_ms), execution).await
}

pub(super) fn is_read_only_command(command: &str) -> bool {
    crate::security::shell::commands(command).is_some_and(|parts| {
        !parts.is_empty()
            && parts
                .iter()
                .all(|part| crate::security::shell::reads_only(part, false, &|_| false))
    })
}

pub(super) fn timeout(ms: Option<u64>) -> u64 {
    ms.unwrap_or(DEFAULT_TIMEOUT_MS).min(MAX_TIMEOUT_MS)
}

/// Runs the user's `!command` in the same sandbox as model commands.
pub async fn run_for_user(command: &str) -> ToolOutput {
    super::snapshot::wait().await;
    let execution = match super::scheduling::acquire(super::scheduling::Access::Workspace).await {
        Ok(guard) => guard,
        Err(held) => return ToolOutput::error(held),
    };
    let mut timed_out = false;
    run_command(command, DEFAULT_TIMEOUT_MS, &mut timed_out, execution, None).await
}

/// Runs `command` in the foreground for at most `timeout_ms`. When a
/// message for the model has waited too long meanwhile, the command goes on
/// in `shells`, so that the model can read it.
async fn run_command(
    command: &str,
    timeout_ms: u64,
    timed_out: &mut bool,
    execution: super::scheduling::Guard,
    shells: Option<std::sync::Arc<super::shells::Shells>>,
) -> ToolOutput {
    let started = std::time::Instant::now();
    let (child, sandboxed) = match spawn(command) {
        Ok(spawned) => spawned,
        Err(e) => return ToolOutput::error(e),
    };
    let leave = async {
        match &shells {
            Some(shells) => shells.foreground_wanted().await,
            None => std::future::pending().await,
        }
    };
    let (ended, stdout, stderr) =
        capture_until(child, timeout_ms, "bash", "bash-stderr", leave).await;
    let text = joined(&stdout, &stderr);
    let waited = match (ended, &shells) {
        (Ended::Waited(waited), _) => waited,
        (Ended::Left(child), Some(shells)) => {
            let running = super::shells::Foreground {
                child,
                sandboxed,
                execution,
                started,
            };
            return left_foreground(&shells.adopt(command, running), started, &text);
        }
        (Ended::Left(_), None) => {
            unreachable!("only a conversation's command leaves the foreground")
        }
    };
    *timed_out = waited.is_err();
    let status = match waited {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => return ToolOutput::error(format!("Failed to run command: {e}")),
        Err(_) if text.is_empty() => {
            return ToolOutput::error(format!("Command timed out after {timeout_ms} ms"));
        }
        Err(_) => {
            return ToolOutput::error(format!("{text}\n[command timed out after {timeout_ms} ms]"));
        }
    };
    let output = match status.code() {
        Some(0) => ToolOutput::ok(if text.is_empty() {
            "(no output)".into()
        } else {
            text
        }),
        Some(code) => ToolOutput::error(format!("{text}\n[exit code {code}]")),
        None => return ToolOutput::error(format!("{text}\n[terminated by signal]")),
    };
    match super::spill::for_script() {
        true => output
            .with_value(json!({"stdout": stdout, "stderr": stderr, "exitCode": status.code()})),
        false => output,
    }
}

/// What the model is told of a command that goes on as `id`. For a script
/// it is an error, which ends the script: the message waits for that too.
fn left_foreground(id: &str, started: std::time::Instant, output: &str) -> ToolOutput {
    let seconds = started.elapsed().as_secs();
    let output = if output.is_empty() { "(none)" } else { output };
    let note = format!(
        "Not a failure: after {seconds}s this command was moved to the background as {id}, where it goes on without \
         a timeout, because a message for you is waiting. Do not run it again. You will be told when it exits; \
         bash_output has its further output, and wait_tasks waits for it. Output so far:\n{output}"
    );
    match super::spill::for_script() {
        true => ToolOutput::error(format!(
            "{note}\n\nEnd this script here, so that you can read the message."
        )),
        false => ToolOutput::ok(note),
    }
}

/// Both streams as the model is shown them.
pub(super) fn joined(stdout: &str, stderr: &str) -> String {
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

type WaitResult = Result<std::io::Result<std::process::ExitStatus>, tokio::time::error::Elapsed>;

/// How waiting for a command ended.
enum Ended {
    Waited(WaitResult),
    /// It still runs, and has its pipes back.
    Left(Child),
}

/// Drain both pipes while waiting. Bash and SSH report exit failures differently.
pub(super) async fn capture(
    child: Child,
    timeout_ms: u64,
    stdout_label: &'static str,
    stderr_label: &'static str,
) -> (WaitResult, String, String) {
    let never = std::future::pending();
    match capture_until(child, timeout_ms, stdout_label, stderr_label, never).await {
        (Ended::Waited(waited), stdout, stderr) => (waited, stdout, stderr),
        (Ended::Left(_), ..) => unreachable!("nothing asked to leave it running"),
    }
}

/// [`capture`], unless `leave` resolves first: then the command is left
/// running, with the output so far.
async fn capture_until(
    mut child: Child,
    timeout_ms: u64,
    stdout_label: &'static str,
    stderr_label: &'static str,
    leave: impl Future<Output = ()>,
) -> (Ended, String, String) {
    // On a timeout, or when this call is dropped (the turn was
    // cancelled), everything the command started goes too.
    let mut group = KillGroup(child.id());
    let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
    let (mut out, mut err) = (
        Capture::new(stdout_label, MAX_OUTPUT_BYTES),
        Capture::new(stderr_label, MAX_OUTPUT_BYTES),
    );

    let waited = {
        let mut reading = pin!(async {
            tokio::join!(
                fill(&mut out, stdout.as_mut()),
                fill(&mut err, stderr.as_mut())
            )
        });
        let mut read_done = false;
        let waiting = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
            loop {
                tokio::select! {
                    _ = &mut reading, if !read_done => read_done = true,
                    status = child.wait() => {
                        // Jobs it left running in the background are
                        // the command's intent; leave them be.
                        if status.is_ok() {
                            group.0 = None;
                        }
                        break status;
                    }
                }
            }
        });
        let waited = tokio::select! {
            biased;
            waited = waiting => Some(waited),
            () = leave => None,
        };
        // A background job can hold the pipes open after bash exits, so
        // only wait a moment for the rest of the output.
        if waited.as_ref().is_some_and(Result::is_ok) && !read_done {
            let _ = tokio::time::timeout(PIPE_GRACE, reading).await;
        }
        waited
    };

    let ended = match waited {
        Some(waited) => Ended::Waited(waited),
        None => {
            group.0 = None;
            (child.stdout, child.stderr) = (stdout, stderr);
            Ended::Left(child)
        }
    };
    let stderr = if err.is_empty() {
        String::new()
    } else {
        err.text().await
    };
    (ended, out.text().await, stderr)
}

/// Variables holding the harness's own credentials, which the commands the
/// model runs never see.
pub const CREDENTIAL_VARS: [&str; 4] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "DEEPSEEK_API_KEY",
];

/// The `shell` section of the settings file.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Credential variables to leave in the commands' environment after all.
    #[serde(default)]
    pub keep_env: Vec<String>,
    /// Whether commands get the login shell's environment (default true).
    pub snapshot: Option<bool>,
}

static HIDDEN_ENV: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());

/// Removes `names` from the environment of the commands the model runs,
/// besides the ones removed already: a key the settings stop naming may
/// still have been read.
pub fn hide_env(names: impl IntoIterator<Item = String>) {
    HIDDEN_ENV.write().unwrap().extend(names);
}

/// The enabled plugins' `bin/` directories, which the commands the model
/// runs have on their `PATH`.
static EXTRA_DIRS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Puts `dirs` on the `PATH` of the commands the model runs, after the
/// directories already there, so they cannot shadow a system command; they
/// replace the ones given before.
pub fn add_to_path(dirs: Vec<PathBuf>) {
    *EXTRA_DIRS.write().unwrap() = dirs;
}

/// The commands the directories [`add_to_path`] added hold, sorted.
pub fn added_commands() -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    let mut names: Vec<String> = EXTRA_DIRS
        .read()
        .unwrap()
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter(|e| {
            e.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Starts `bash -c command` with its output piped, in the sandbox when it
/// is on, in a process group of its own so its children can be killed with
/// it. Keep the guard until the process exits.
pub(super) fn spawn(command: &str) -> Result<(Child, Option<sandbox::Guard>), String> {
    crate::subagent::worktree::check_command(command)?;
    // A subagent in a worktree runs its commands there.
    let command = &super::workdir::command(command);
    let guarded = crate::subagent::worktree::bash_command(command);
    let command = guarded.as_deref().unwrap_or(command);
    let (mut cmd, guard) = match sandbox::active() {
        Some(sandbox) => match sandbox.command("bash", ["-c", command]) {
            Ok((cmd, guard)) => (cmd, Some(guard)),
            Err(e) => return Err(format!("Failed to spawn bash: {e}")),
        },
        None => {
            let mut cmd = Command::new("bash");
            cmd.arg("-c").arg(command).process_group(0);
            (cmd, None)
        }
    };
    // The login shell's environment, then the plugins' directories after
    // its `PATH`, then without the credentials.
    let snapshot = super::snapshot::vars();
    cmd.envs(snapshot.iter().map(|(name, value)| (name, value)));
    let dirs = EXTRA_DIRS.read().unwrap();
    if !dirs.is_empty() {
        let base = snapshot
            .iter()
            .find(|(name, _)| name == "PATH")
            .map(|(_, v)| v.clone());
        let base = base
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        if let Ok(path) =
            std::env::join_paths(std::env::split_paths(&base).chain(dirs.iter().cloned()))
        {
            cmd.env("PATH", path);
        }
    }
    if let Some((hooks, _)) = crate::extensions::skills::context() {
        cmd.envs(hooks.environment());
    }
    for name in HIDDEN_ENV.read().unwrap().iter() {
        cmd.env_remove(name);
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    child
        .map(|child| (child, guard))
        .map_err(|e| format!("Failed to spawn bash: {e}"))
}

/// Reads a stream to its end into `capture`, which holds only its start
/// and end in memory: the stream is drained, so the command never blocks
/// on a full pipe.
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

/// Kills a process group with SIGKILL when dropped, unless its id was
/// cleared.
pub(crate) struct KillGroup(pub(crate) Option<u32>);

impl Drop for KillGroup {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            // SAFETY: killpg only sends a signal.
            unsafe { libc::killpg(id as libc::pid_t, libc::SIGKILL) };
        }
    }
}

/// Shell commands whose work is reading, searching or listing files; the
/// file tools do this better and faster, and code scripts can filter them.
const FILE_INSPECTION: &[&str] = &[
    "ack", "ag", "awk", "bat", "cat", "cut", "egrep", "fd", "fgrep", "file", "find", "gawk",
    "grep", "head", "less", "ls", "more", "nl", "rg", "sed", "sort", "stat", "tail", "tree", "tr",
    "uniq", "wc",
];

/// The first non-`cd` command of `command` if it is a shell file read,
/// search or listing command, or `git grep`/`git ls-files`. Used only for
/// efficiency feedback, never to refuse a command. Pipelines starting with a program (`cargo test |
/// grep failed`) are left alone, as is anything the shell parser cannot
/// split.
pub(crate) fn inspects_files(command: &str) -> Option<&'static str> {
    for part in crate::security::shell::commands(command)? {
        let part = crate::security::shell::strip_wrappers(part, true);
        let Some(word) = part.split_whitespace().next() else {
            continue;
        };
        let name = word.rsplit('/').next().unwrap_or(word);
        if name == "cd" {
            continue;
        }
        if let Some(&hit) = FILE_INSPECTION.iter().find(|&&entry| entry == name) {
            return Some(hit);
        }
        if name == "git" {
            return git_file_inspection(part);
        }
        return None;
    }
    None
}

/// `git grep` or `git ls-files` from a `git` command line, if it is one.
fn git_file_inspection(command: &str) -> Option<&'static str> {
    let mut words = command.split_whitespace().skip(1);
    while let Some(word) = words.next() {
        if word.starts_with('-') {
            if matches!(word, "-C" | "-c" | "--git-dir" | "--work-tree") {
                words.next();
            }
            continue;
        }
        return match word {
            "grep" => Some("git grep"),
            "ls-files" => Some("git ls-files"),
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::inspects_files;

    #[test]
    fn detects_shell_file_reads_and_searches() {
        for command in [
            "grep -rn foo .",
            "cd /repo && grep -rn foo .",
            "cd /repo && sed -n '1,120p' src/main.rs",
            "cat Cargo.toml | head -20",
            "ls -la",
            "find src -name '*.rs'",
            "rg foo src",
            "git grep foo",
            "git -C repo ls-files",
        ] {
            assert!(inspects_files(command).is_some(), "{command}");
        }
    }

    #[test]
    fn leaves_commands_that_do_real_work_alone() {
        for command in [
            "cargo test",
            "cargo test 2>&1 | grep failed",
            "cd /repo && cargo build",
            "git status --short | head -5",
            "echo foo | grep foo",
            "python3 - <<'EOF'\nprint('grep')\nEOF",
        ] {
            assert_eq!(inspects_files(command), None, "{command}");
        }
    }
}
