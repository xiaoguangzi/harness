use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::process::Command;

use super::{Tool, ToolOutput, parse_input};
use crate::runtime::{
    self, OnSteer, Phase,
    process::{self, Outcome, Process},
};
use crate::security::sandbox;

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub(super) const MAX_TIMEOUT_MS: u64 = 600_000;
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

async fn monitored(
    command: &str,
    limit: u64,
    yield_ms: Option<u64>,
    execution: super::scheduling::Guard,
) -> ToolOutput {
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
        yield_ms,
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
    yield_time_ms: Option<u64>,
    #[serde(default)]
    run_in_background: bool,
    #[serde(default)]
    background_kind: super::shells::Kind,
    resource: Option<String>,
}

#[async_trait]
impl Tool for BashTool {
    fn drains_on_cancel(&self) -> bool {
        true
    }

    fn on_steer(&self) -> OnSteer {
        OnSteer::Cooperate
    }

    fn access(&self, input: &Value) -> super::scheduling::Access {
        use super::scheduling::Access;
        match input["resource"].as_str() {
            None if input["command"].as_str().is_some_and(is_read_only_command) => {
                Access::WorkspaceRead
            }
            None | Some("workspace") => Access::Workspace,
            Some(key) if valid_resource(key) => Access::Resource(key.into()),
            Some(_) => Access::Concurrent, // rejected before spawn
        }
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
         Background commands return a shell id and hold their resource until exit. Conflicting calls return promptly \
         with the blocker. Use bash_output for logs, wait_tasks for required results and kill_shell to stop. \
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
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_MS,
                    "description": "Timeout in milliseconds (default 120000, max 600000); not for background commands."
                },
                "yield_time_ms": {
                    "type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_MS,
                    "description": "Return a shell id and partial output after this long if still running. The command keeps its original timeout. Omit to wait until exit or a new instruction."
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
        runtime::dispatch(self, input).await
    }

    async fn run_admitted(&self, input: Value, guard: super::scheduling::Guard) -> ToolOutput {
        if let Err(reason) = runtime::admission(Phase::Preparing, super::snapshot::wait()).await {
            return ToolOutput::error(reason);
        }
        runtime::phase(Phase::Running);
        let mut out = execute(input, guard).await;
        if let Some(failure) = super::snapshot::take_failure() {
            out.content.push_str(&format!("\n\n{failure}"));
        }
        out
    }
}

fn valid_resource(key: &str) -> bool {
    !key.trim().is_empty() && key.trim() == key && key.len() <= 200 && !key.starts_with("file:")
}

async fn execute(input: Value, guard: super::scheduling::Guard) -> ToolOutput {
    let input: Input = parse_input!(input);
    if input.timeout_ms == Some(0) {
        return ToolOutput::error("timeout_ms must be greater than zero");
    }
    if input.run_in_background
        && input.background_kind == super::shells::Kind::Service
        && matches!(input.resource.as_deref(), None | Some("workspace"))
    {
        return ToolOutput::error(
            "A background service needs an explicit resource, e.g. service:web, so it does not lock all workspace commands indefinitely",
        );
    }
    if input
        .resource
        .as_deref()
        .is_some_and(|key| !valid_resource(key))
    {
        return ToolOutput::error(
            "resource must be a nonempty name up to 200 bytes without surrounding whitespace; file: is reserved",
        );
    }
    if let Some(ms) = input.yield_time_ms
        && (input.run_in_background || !(1..=MAX_TIMEOUT_MS).contains(&ms))
    {
        return ToolOutput::error(
            "yield_time_ms must be 1..600000 and is only for foreground commands",
        );
    }
    if input.run_in_background {
        let Some(shells) = super::shells::current() else {
            return ToolOutput::error("Background commands only run within a conversation");
        };
        return match shells
            .start(&input.command, input.background_kind, guard)
            .await
        {
            Ok(id) => ToolOutput::ok(format!(
                "Started in the background as {id}. Read its output with bash_output, and stop it with \
                 kill_shell. Continue independent work; use wait_tasks when you need its result. \
                 Otherwise you will be told when it exits. Don't poll it in a loop."
            )),
            Err(e) => ToolOutput::error(e),
        };
    }
    monitored(
        &input.command,
        timeout(input.timeout_ms),
        input.yield_time_ms,
        guard,
    )
    .await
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

/// Runs the user's `!command` in the same sandbox as model commands, through
/// the same task registration and dispatcher admission as tool calls: waiting
/// for the workspace is observable, a background holder reports the conflict
/// after the usual patience, and a dropped turn cancels it.
pub async fn run_for_user(command: &str) -> ToolOutput {
    runtime::call("user", "bash", None, async {
        if let Err(reason) = runtime::admission(Phase::Preparing, super::snapshot::wait()).await {
            return ToolOutput::error(reason);
        }
        let execution = match runtime::acquire(super::scheduling::Access::Workspace).await {
            Ok(guard) => guard,
            Err(held) => {
                runtime::outcome(true);
                return ToolOutput::error(held);
            }
        };
        let mut timed_out = false;
        let output = run_command(
            command,
            DEFAULT_TIMEOUT_MS,
            &mut timed_out,
            execution,
            None,
            None,
        )
        .await;
        runtime::outcome(output.is_error);
        output
    })
    .await
}

async fn run_command(
    command: &str,
    timeout_ms: u64,
    timed_out: &mut bool,
    execution: super::scheduling::Guard,
    shells: Option<std::sync::Arc<super::shells::Shells>>,
    yield_ms: Option<u64>,
) -> ToolOutput {
    let process = match spawn(command, execution, Some(timeout_ms), false).await {
        Ok(spawned) => spawned,
        Err(e) => return ToolOutput::error(e),
    };
    let (waited, stdout, stderr) = match process
        .collect(
            command,
            ("bash", "bash-stderr"),
            shells.as_deref(),
            yield_ms,
        )
        .await
    {
        Outcome::Background(output) => return output,
        Outcome::Exit(status, stdout, stderr) => (status, stdout, stderr),
    };
    let text = process::joined(&stdout, &stderr);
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
pub(super) async fn spawn(
    command: &str,
    execution: super::scheduling::Guard,
    timeout: Option<u64>,
    service: bool,
) -> Result<Process, String> {
    let (mut cmd, guard) = prepare(command)?;
    // Keep the worktree's ownership pin until the process has started, so a
    // concurrent settle or sweep cannot remove the checkout underneath it.
    let pin = crate::subagent::worktree::pin_current()?;
    if runtime::current().is_some_and(|rt| rt.manager().persistent()) && runtime::ticket().is_some()
    {
        let spawned = runtime::supervisor::spawn(cmd, guard, execution, timeout, service)
            .await
            .map_err(|e| format!("Failed to start supervised Bash: {e:#}"));
        drop(pin);
        return spawned;
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed to spawn bash: {e}"))?;
    drop(pin);
    Ok(Process::new(child, guard, execution, timeout))
}

fn prepare(command: &str) -> Result<(Command, Option<sandbox::Guard>), String> {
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
    Ok((cmd, guard))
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
