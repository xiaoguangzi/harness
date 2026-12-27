//! Explicit remote command targets configured by the user. Files, terminals
//! and the normal Bash tool remain in the local workspace.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub targets: BTreeMap<String, Target>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub directory: String,
    pub identity_file: Option<PathBuf>,
}

/// Connection information safe to show in the application. Authentication
/// files and their contents are deliberately omitted.
#[derive(Debug, Serialize)]
pub struct TargetStatus {
    pub name: String,
    pub host: String,
    pub user: Option<String>,
    pub port: u16,
    pub directory: String,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        if self.targets.len() > 64 {
            bail!("ssh supports at most 64 configured targets");
        }
        for (name, target) in &self.targets {
            if name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            {
                bail!(
                    "ssh target names must contain 1 to 64 letters, digits, underscores or hyphens"
                );
            }
            target
                .validate()
                .map_err(|e| anyhow::anyhow!("ssh target `{name}` {e}"))?;
        }
        Ok(())
    }
}

impl Target {
    fn validate(&self) -> Result<()> {
        if self.host.is_empty()
            || self.host.len() > 253
            || self.host.starts_with('-')
            || !self
                .host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-:_".contains(&c))
        {
            bail!("needs a hostname or IP address without SSH options or a user prefix");
        }
        if let Some(user) = &self.user
            && (user.is_empty()
                || user.len() > 64
                || user.starts_with('-')
                || !user
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)))
        {
            bail!("has an invalid user name");
        }
        if self.port == Some(0) {
            bail!("needs a port greater than zero");
        }
        if !self.directory.starts_with('/')
            || self.directory.len() > 4096
            || self.directory.chars().any(char::is_control)
        {
            bail!("needs an absolute remote directory without control characters");
        }
        if let Some(path) = &self.identity_file {
            let path = path.to_string_lossy();
            if path.is_empty()
                || path.chars().any(char::is_control)
                || !(path.starts_with('/') || path.starts_with("~/"))
            {
                bail!("needs an absolute identity_file path or one starting with ~/");
            }
        }
        Ok(())
    }

    pub fn status(&self, name: &str) -> TargetStatus {
        TargetStatus {
            name: name.into(),
            host: self.host.clone(),
            user: self.user.clone(),
            port: self.port.unwrap_or(22),
            directory: self.directory.clone(),
        }
    }

    /// Arguments passed directly to OpenSSH. User SSH configuration is not
    /// loaded, forwarding and interactive authentication stay disabled and
    /// unknown host keys fail. Establish trust outside Harness first.
    pub fn arguments(&self, command: &str) -> Result<Vec<OsString>> {
        self.validate()?;
        if command.is_empty() || command.len() > 256 * 1024 || command.contains('\0') {
            bail!("ssh command must contain 1 to 262144 bytes without NUL characters");
        }
        let mut args: Vec<OsString> = [
            "-F",
            "/dev/null",
            "-n",
            "-T",
            "-a",
            "-x",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "PermitLocalCommand=no",
            "-o",
            "EscapeChar=none",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "ConnectionAttempts=1",
            "-o",
            "ConnectTimeout=15",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        args.extend([
            OsString::from("-p"),
            self.port.unwrap_or(22).to_string().into(),
        ]);
        if let Some(user) = &self.user {
            args.extend([OsString::from("-l"), user.into()]);
        }
        if let Some(path) = &self.identity_file {
            let path = match path.to_str().and_then(|p| p.strip_prefix("~/")) {
                Some(relative) => std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .ok_or_else(|| {
                        anyhow::anyhow!("HOME is needed to expand the SSH identity_file")
                    })?
                    .join(relative),
                None => path.clone(),
            };
            args.extend([OsString::from("-i"), path.into_os_string()]);
        }
        // OpenSSH joins remote command arguments with spaces. Supplying one
        // quoted command keeps the configured directory and shell input exact.
        args.extend([
            OsString::from("--"),
            self.host.clone().into(),
            format!(
                "cd {} || exit 1\nexec bash --noprofile --norc -c {}",
                quote(&self.directory),
                quote(command)
            )
            .into(),
        ]);
        Ok(args)
    }
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
