//! Remote shell execution is explicit. File tools, checkpoints and the
//! workspace terminal continue to refer to the local machine.

use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, bail};
use async_trait::async_trait;
use harness_workspace::runtime::{Config, Target, TargetStatus};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use super::bash::{self, MAX_TIMEOUT_MS};
use super::{Tool, ToolOutput, parse_input, scheduling};
use crate::runtime::{
    self, OnSteer,
    process::{self, Outcome, Process},
};
use crate::security::sandbox;

static CONFIG: OnceLock<Arc<Config>> = OnceLock::new();

/// Only startup reads this user-owned configuration. A model cannot choose
/// connection options, authentication files or an unconfigured destination.
pub fn configure(config: Config) -> Result<()> {
    config.validate()?;
    if CONFIG.set(Arc::new(config)).is_err() {
        bail!("SSH targets have already been configured");
    }
    Ok(())
}

pub fn statuses() -> Vec<TargetStatus> {
    CONFIG
        .get()
        .into_iter()
        .flat_map(|c| &c.targets)
        .map(|(name, target)| target.status(name))
        .collect()
}

/// Leave the tool out of the prompt when no remote targets are configured.
pub fn tool() -> Option<SshTool> {
    let config = CONFIG.get()?.clone();
    (!config.targets.is_empty()).then_some(SshTool { config })
}

pub struct SshTool {
    config: Arc<Config>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    target: String,
    command: String,
    timeout_ms: Option<u64>,
}

#[async_trait]
impl Tool for SshTool {
    fn name(&self) -> &str {
        "ssh"
    }

    fn description(&self) -> &str {
        "Run a Bash command over SSH on a user-configured remote target. The target and command are shown for permission approval. \
         Local file tools, previews and checkpoints stay on this machine. Remote writes are not checkpointed or copied back. \
         Each call starts in the target's configured directory. The local OS sandbox contains the SSH client only. \
         SSH requires previously trusted host keys and noninteractive key or agent authentication. \
         Cancel or timeout closes the SSH connection. Detached remote processes may continue running."
    }

    fn input_schema(&self) -> Value {
        let targets: Vec<_> = self.config.targets.keys().collect();
        json!({
            "type": "object",
            "properties": {
                "target": {"type": "string", "enum": targets, "description": "The configured remote target."},
                "command": {"type": "string", "description": "The command executed by remote Bash in the configured directory."},
                "timeout_ms": {"type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_MS, "description": "Default 120000, maximum 600000."}
            },
            "required": ["target", "command"],
            "additionalProperties": false
        })
    }

    fn access(&self, input: &Value) -> scheduling::Access {
        match input["target"]
            .as_str()
            .filter(|name| self.config.targets.contains_key(*name))
        {
            Some(name) => scheduling::Access::Resource(format!("ssh:{name}")),
            None => scheduling::Access::Workspace,
        }
    }

    fn drains_on_cancel(&self) -> bool {
        true
    }

    fn on_steer(&self) -> OnSteer {
        OnSteer::Cooperate
    }

    async fn run(&self, input: Value) -> ToolOutput {
        runtime::dispatch(self, input).await
    }

    async fn run_admitted(&self, input: Value, guard: scheduling::Guard) -> ToolOutput {
        let input: Input = parse_input!(input);
        let Some(target) = self.config.targets.get(&input.target) else {
            return ToolOutput::error(
                "Unknown SSH target. Only targets configured by the user can be reached.",
            );
        };
        if input.timeout_ms == Some(0) {
            return ToolOutput::error("timeout_ms must be greater than zero");
        }
        let (command, sandbox) = match command(target, &input.command) {
            Ok(command) => command,
            Err(error) => return ToolOutput::error(error),
        };
        let mut output = run_process(
            command,
            bash::timeout(input.timeout_ms),
            sandbox,
            guard,
            &format!("ssh {}", input.target),
        )
        .await;
        output.content = format!(
            "[remote target {} in {}]\n{}",
            input.target, target.directory, output.content
        );
        output
    }
}

fn command(
    target: &Target,
    input: &str,
) -> std::result::Result<(Command, Option<sandbox::Guard>), String> {
    let args = target.arguments(input).map_err(|e| e.to_string())?;
    let (mut command, guard) = match sandbox::active() {
        Some(sandbox) => sandbox
            .command("ssh", args)
            .map(|(command, guard)| (command, Some(guard)))
            .map_err(|e| format!("Cannot start SSH in the OS sandbox. {e}"))?,
        None => {
            let mut command = Command::new("ssh");
            command.args(args).process_group(0);
            (command, None)
        }
    };
    // The client needs the user's key agent and known_hosts. It gets no
    // model credentials, plugin environment or SendEnv configuration.
    command.env_clear();
    for name in ["HOME", "PATH", "SSH_AUTH_SOCK", "TMPDIR", "LANG", "LC_ALL"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    Ok((command, guard))
}

async fn run_process(
    mut command: Command,
    timeout_ms: u64,
    sandbox: Option<sandbox::Guard>,
    guard: scheduling::Guard,
    label: &str,
) -> ToolOutput {
    let child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return ToolOutput::error(format!("Failed to start SSH. {error}")),
    };
    let process = Process::new(child, sandbox, guard, Some(timeout_ms));
    let shells = super::shells::current();
    let (waited, stdout, stderr) = match process
        .collect(label, ("ssh", "ssh-stderr"), shells.as_deref(), None)
        .await
    {
        Outcome::Background(output) => return output,
        Outcome::Exit(status, stdout, stderr) => (status, stdout, stderr),
    };
    let text = process::joined(&stdout, &stderr);
    match waited {
        Ok(Ok(status)) if status.success() => ToolOutput::ok(if text.is_empty() {
            "(no output)".into()
        } else {
            text
        }),
        Ok(Ok(status)) => ToolOutput::error(format!(
            "{text}\n[SSH exit {}]",
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into())
        )),
        Ok(Err(error)) => ToolOutput::error(format!("{text}\n[SSH wait failed, {error}]")),
        Err(_) => ToolOutput::error(format!(
            "{text}\n[SSH timed out after {timeout_ms} ms. The connection was closed. Detached remote processes may continue.]"
        )),
    }
}
