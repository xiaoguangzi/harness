//! The settings file, `~/.harness/settings.json`: the model and provider
//! setup, MCP servers, the sandbox, hooks and plugins in one place.
//!
//! ```json
//! {
//!   "model": "relay-a/claude-opus-5",
//!   "effort": "high",
//!   "providers": { "relay-a": { "protocol": "anthropic", "base_url": "...", "api_key": "${RELAY_A_KEY}" } },
//!   "mcpServers": { "exa": { "url": "https://mcp.exa.ai/mcp" } },
//!   "deepseek": { "api_key": "${DEEPSEEK_API_KEY}" },
//!   "sandbox": { "enabled": true, "network": false },
//!   "hooks": { "PostToolUse": [{ "matcher": "Edit|Write", "hooks": [{ "type": "command", "command": "fmt.sh" }] }] },
//!   "enabledPlugins": { "commit-commands@claude-plugins-official": true }
//! }
//! ```
//!
//! `--settings FILE` or `$HARNESS_SETTINGS` reads another file instead.
//! `harness plugin …` changes it through [`edit`], which keeps the rest of
//! the file as it is.
//! Nothing is read from the project: a repository could otherwise send
//! requests carrying your API keys to its own server, start MCP commands or
//! hooks, or loosen the sandbox.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::extensions::{hooks, mcp, plugins};
use crate::llm::Effort;
use crate::llm::config::ProviderConfig;
use crate::security::sandbox;
use crate::tools::bash;
use crate::util::env_refs;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusLine {
    #[serde(rename = "type")]
    _kind: StatusKind,
    pub command: String,
    /// Claude Code's spacing around the line; unused.
    #[serde(rename = "padding")]
    _padding: Option<u16>,
}

#[derive(Debug, Clone, Deserialize)]
enum StatusKind {
    #[serde(rename = "command")]
    Command,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub project_doc_fallback_filenames: Option<Vec<String>>,
    /// Desktop capability loading. Executable configuration remains user-owned.
    #[serde(default)]
    pub desktop: Desktop,
    /// Per-item overrides for the desktop only. Never delete CLI configuration.
    #[serde(default, rename = "desktopDisabledSkills")]
    pub desktop_disabled_skills: std::collections::BTreeSet<String>,
    #[serde(default, rename = "desktopDisabledMcpServers")]
    pub desktop_disabled_mcp_servers: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub ssh: harness_workspace::runtime::Config,
    /// `<provider>/<model>`, or a bare model name.
    pub model: Option<String>,
    pub subagent_model: Option<String>,
    /// Optional provider/model for independent advice.
    pub advisor_model: Option<String>,
    /// The model that names conversations automatically; `None` follows the
    /// default model.
    pub title_model: Option<String>,
    pub effort: Option<Effort>,
    pub max_tokens: Option<u32>,
    pub context_window: Option<u32>,
    /// Give the model the `code` tool, JavaScript that calls its other
    /// tools. Default: on.
    pub code_mode: Option<bool>,
    /// Give the model the `chrome_*` tools, which use the user's own
    /// browser through the harness extension. Default: off.
    pub chrome: Option<bool>,
    /// Keep memories across conversations and give them to new ones.
    /// Default: on.
    pub memory: Option<bool>,
    /// Start a conversation with a snapshot of the git repository. Default: on.
    pub git_status: Option<bool>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: BTreeMap<String, mcp::ServerConfig>,
    /// The DeepSeek web tools' key, on its own: it is not one of the
    /// model's providers.
    #[serde(default)]
    pub deepseek: Option<crate::tools::deepseek::Config>,
    #[serde(default)]
    pub sandbox: sandbox::Config,
    #[serde(default)]
    pub permissions: crate::security::permissions::Config,
    #[serde(default)]
    pub shell: bash::Config,
    #[serde(default)]
    pub hooks: hooks::Config,
    /// How subagent worktrees are made and kept.
    #[serde(default)]
    pub worktree: crate::subagent::worktree::Config,
    /// `"<plugin>@<marketplace>": true` for each plugin to load.
    #[serde(default, rename = "enabledPlugins")]
    pub enabled_plugins: BTreeMap<String, bool>,
    /// Marketplaces to find plugins in, by name, besides the official one.
    #[serde(default, rename = "extraKnownMarketplaces")]
    pub extra_known_marketplaces: BTreeMap<String, plugins::Marketplace>,
    /// The line under the REPL's input box, from a command.
    #[serde(rename = "statusLine")]
    pub status_line: Option<StatusLine>,
    /// Each plugin's answers to its `userConfig`, by plugin id; the
    /// sensitive ones are kept elsewhere.
    #[serde(default, rename = "pluginConfigs")]
    pub plugin_configs: BTreeMap<String, PluginConfig>,
}

/// Accepts any JSON value and discards it: used for settings fields that
/// were removed but may still be present in files saved by older versions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Ignored;

impl<'de> Deserialize<'de> for Ignored {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        <serde::de::IgnoredAny as Deserialize>::deserialize(deserializer)?;
        Ok(Self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Desktop {
    /// Automatic access to the user's Chrome. Inherit the user-level switch
    /// until they choose a desktop-specific value.
    pub chrome: Option<bool>,
    pub skills: bool,
    pub mcp: bool,
    pub subagents: bool,
    /// Ignored: tool modes were removed. Accepted and dropped from
    /// serialization so settings files written by older versions still load.
    #[serde(default, rename = "tool_mode", skip_serializing)]
    _legacy_tool_mode: Ignored,
    /// Run the model's Bash and SSH commands and edits without asking, as the
    /// CLI does; the `permissions` rules still hold. Default: off, every one
    /// of them asks.
    pub full_access: bool,
    /// Load the declarative parts (skills, commands, agents) of the enabled
    /// user plugins. Plugin hooks, MCP and LSP servers and `bin/` stay off.
    pub plugins: bool,
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            chrome: None,
            skills: false,
            mcp: false,
            subagents: true,
            _legacy_tool_mode: Ignored,
            full_access: false,
            plugins: false,
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfig {
    #[serde(default)]
    pub options: Map<String, Value>,
}

static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Takes `--settings FILE` (or `--settings=FILE`) out of the command line.
pub fn parse_flag(args: Vec<String>) -> Result<(Option<PathBuf>, Vec<String>)> {
    let mut path = None;
    let mut rest = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--settings" {
            let Some(file) = args.next() else {
                bail!("--settings needs a file")
            };
            path = Some(PathBuf::from(file));
        } else if let Some(file) = arg.strip_prefix("--settings=") {
            path = Some(PathBuf::from(file));
        } else {
            rest.push(arg);
        }
    }
    Ok((path, rest))
}

/// Chooses the settings file: `flag`, else `$HARNESS_SETTINGS`, else
/// `~/.harness/settings.json`. Call once, before [`path`].
pub fn set_path(flag: Option<PathBuf>) {
    let env = std::env::var_os("HARNESS_SETTINGS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home = || crate::util::harness_home().map(|dir| dir.join("settings.json"));
    let _ = PATH.set(flag.or(env).or_else(home));
}

/// The settings file, or `None` without one (no home directory).
pub fn path() -> Option<&'static Path> {
    PATH.get_or_init(|| None).as_deref()
}

impl Settings {
    /// Reads the settings file; a missing or empty one is all defaults.
    pub fn load() -> Result<Self> {
        let Some(path) = path() else {
            return Ok(Self::default());
        };
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn desktop_config(&self) -> Desktop {
        Desktop {
            chrome: Some(self.desktop.chrome.or(self.chrome).unwrap_or(false)),
            ..self.desktop
        }
    }

    pub fn desktop_mcp(&self) -> BTreeMap<String, mcp::ServerConfig> {
        self.mcp_servers
            .iter()
            .filter(|(name, _)| {
                self.desktop.mcp && !self.desktop_disabled_mcp_servers.contains(*name)
            })
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect()
    }

    pub fn parse(text: &str) -> Result<Self> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        Ok(serde_json::from_str(text)?)
    }

    /// Leaves out what `--bare` does not load: MCP servers, hooks and the
    /// enabled plugins.
    pub fn strip_for_bare(&mut self) {
        if crate::util::bare() {
            self.mcp_servers.clear();
            self.hooks.clear();
            self.enabled_plugins.clear();
        }
    }

    /// The variables holding credentials the harness sends: the default
    /// providers' keys, the DeepSeek tools' key, and the ones the
    /// providers' `api_key` and headers and the MCP servers' headers refer
    /// to, but those `shell.keep_env` keeps. The commands the model runs
    /// don't get them.
    pub fn credential_vars(&self) -> Vec<String> {
        let providers = self
            .providers
            .values()
            .flat_map(|p| p.api_key.iter().chain(p.headers.values()));
        let mcp = self.mcp_servers.values().flat_map(|s| s.headers.values());
        let deepseek = self
            .deepseek
            .as_ref()
            .into_iter()
            .flat_map(|d| d.api_key.iter());
        let referred = providers
            .chain(mcp)
            .chain(deepseek)
            .flat_map(|v| env_refs(v));
        let mut names: Vec<String> = bash::CREDENTIAL_VARS
            .into_iter()
            .chain(referred)
            .map(String::from)
            .collect();
        names.retain(|n| !self.shell.keep_env.contains(n));
        names.sort();
        names.dedup();
        names
    }
}

/// Changes the settings file with `change`, which gets it as JSON (an
/// empty object if there is none). Keys keep their order and the ones
/// `change` leaves alone stay as they are; the result must still be valid
/// settings, or nothing is written.
pub fn edit<T>(change: impl FnOnce(&mut Map<String, Value>) -> Result<T>) -> Result<T> {
    let path = path().context("no settings file: HOME is not set")?;
    let _lock = crate::util::file_lock(path)?;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut value = match text.trim() {
        "" => Map::new(),
        text => match serde_json::from_str(text)
            .with_context(|| format!("parsing {}", path.display()))?
        {
            Value::Object(map) => map,
            _ => bail!("{} does not hold a JSON object", path.display()),
        },
    };
    let result = change(&mut value)?;
    let text = serde_json::to_string_pretty(&value)? + "\n";
    Settings::parse(&text)
        .with_context(|| format!("the change would make {} invalid", path.display()))?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    write_private(path, &text).with_context(|| format!("writing {}", path.display()))?;
    Ok(result)
}

/// The object at `key` in `map`, made one if it is missing or something
/// else.
pub fn object<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let value = map.entry(key).or_insert_with(|| Value::Object(Map::new()));
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    value.as_object_mut().unwrap()
}

/// Writes a file only its owner can read, as it may hold API keys; an
/// existing file is narrowed to that too.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    crate::util::atomic_write(path, text.as_bytes(), None)
}

/// Config files earlier versions read and this one ignores, so their
/// settings don't silently stop applying.
pub fn legacy_files() -> Vec<PathBuf> {
    let mut files = vec![PathBuf::from(".harness/providers.json")];
    if let Some(dir) = crate::util::harness_home() {
        files.extend(["providers.json", "mcp.json", "sandbox.json"].map(|f| dir.join(f)));
    }
    files.retain(|f| f.exists());
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_tool_mode_setting_is_accepted_and_dropped() {
        let settings =
            Settings::parse(r#"{"desktop":{"tool_mode":"full","full_access":true}}"#).unwrap();
        assert!(settings.desktop.full_access);
        let value = serde_json::to_value(settings.desktop).unwrap();
        assert!(value.get("tool_mode").is_none());
        // Any value from older files, including unknown ones, is ignored.
        assert!(Settings::parse(r#"{"desktop":{"tool_mode":"standard"}}"#).is_ok());
        assert!(Settings::parse(r#"{"desktop":{"tool_mode":"minimal"}}"#).is_ok());
        assert!(Settings::parse(r#"{"desktop":{"tool_mode":null}}"#).is_ok());
    }
}
