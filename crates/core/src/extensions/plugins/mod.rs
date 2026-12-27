//! Plugins in Claude Code's format: a directory bundling skills, commands,
//! agents, hooks and MCP servers, usually installed from a marketplace (a
//! repository listing plugins in `.claude-plugin/marketplace.json`). Codex's
//! and Cursor's plugins are much the same and load too: their manifests
//! (`.codex-plugin/plugin.json`, an Agent Plugins `plugin.json`) and
//! marketplaces (`.agents/plugins/marketplace.json`) are found as well.
//!
//! The settings enable plugins by id, under Claude Code's keys:
//!
//! ```json
//! "enabledPlugins": { "commit-commands@claude-plugins-official": true, "fmt@team": true },
//! "extraKnownMarketplaces": { "team": { "source": { "source": "github", "repo": "org/plugins" } } }
//! ```
//!
//! Marketplaces and plugins in git repositories (or npm packages) are
//! fetched into `~/.harness/plugins` the first time they are needed, and
//! only move on with `/plugins update` (or in the background, for a
//! marketplace with `autoUpdate`); see [`fetch`]. `harness plugin …`
//! ([`manage`]) installs them and edits these settings. A plugin's components are named after it, as in
//! Claude Code: its skill or command `review` is `/<plugin>:review`, its
//! agents `<plugin>:<name>`, its MCP servers `plugin:<plugin>:<server>`
//! (tools `mcp__plugin_<plugin>_<server>__<tool>`), and its hooks run with
//! the user's. `--plugin-dir DIR` loads a plugin from a directory for one
//! run.
//!
//! Only the settings and the command line enable plugins, never the
//! project: a plugin's hooks and MCP servers run commands.

pub(crate) mod archive;
mod fetch;
pub mod manage;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::extensions::hooks;
use crate::extensions::lsp;
use crate::extensions::mcp::ServerConfig;
use crate::extensions::skills::{
    self, PluginDirs, PluginOption, Skill, markdown_files, scoped, stem,
};
use crate::settings::Settings;
use crate::subagent::{self, AgentDef};
pub use fetch::Checkout;
use fetch::Source;

/// The marketplaces Claude Code and Codex know without being told, and
/// their GitHub repositories; the harness knows them too.
const OFFICIAL: &[(&str, &str)] = &[
    (
        "claude-plugins-official",
        "anthropics/claude-plugins-official",
    ),
    ("openai-curated", "openai/plugins"),
];
/// Where a marketplace keeps its catalog: Claude Code's place, Codex's,
/// Cursor's. The directory they are in is the marketplace's root.
const CATALOG_FILES: &[&str] = &[
    ".claude-plugin/marketplace.json",
    ".agents/plugins/marketplace.json",
    ".cursor-plugin/marketplace.json",
];
/// Where a plugin keeps its manifest, in the same order. An Agent Plugins
/// `plugin.json` at the root comes after Claude Code's.
const MANIFEST_FILES: &[&str] = &[
    ".claude-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    ".cursor-plugin/plugin.json",
];
/// The schemas an Agent Plugins manifest (Codex's portable format) names.
const AGENT_PLUGINS_SCHEMA: &str = "https://agent-plugins.org/schemas/";

/// A marketplace under `extraKnownMarketplaces`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marketplace {
    source: MarketplaceSource,
    /// Fetch the latest of it and its plugins in the background at
    /// startup, to use from the next start.
    #[serde(default, rename = "autoUpdate")]
    auto_update: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(tag = "source", rename_all = "lowercase", deny_unknown_fields)]
enum MarketplaceSource {
    /// A GitHub repository, `owner/repo`.
    Github {
        repo: String,
        #[serde(rename = "ref")]
        git_ref: Option<String>,
        /// The marketplace file in it, if not in one of the usual places.
        path: Option<String>,
        #[serde(default, rename = "sparsePaths", skip_serializing_if = "Vec::is_empty")]
        sparse: Vec<String>,
    },
    /// Any git repository.
    Git {
        url: String,
        #[serde(rename = "ref")]
        git_ref: Option<String>,
        path: Option<String>,
        #[serde(default, rename = "sparsePaths", skip_serializing_if = "Vec::is_empty")]
        sparse: Vec<String>,
    },
    /// A directory holding `.claude-plugin/marketplace.json` (or Codex's
    /// `.agents/plugins/marketplace.json`), read in place.
    Directory {
        path: String,
    },
    /// A `marketplace.json`, read in place.
    File {
        path: String,
    },
    Url {
        url: String,
    },
    Npm {
        package: String,
        version: Option<String>,
        registry: Option<String>,
    },
    Settings {
        name: Option<String>,
        owner: Option<Value>,
        plugins: Vec<Value>,
    },
}

/// An enabled plugin, as `/plugins` shows it.
#[derive(Debug, Clone)]
pub struct Plugin {
    /// `<plugin>@<marketplace>`, or `<plugin>@inline` for `--plugin-dir`.
    pub id: String,
    pub description: Option<String>,
    pub version: Option<String>,
    pub root: Option<PathBuf>,
    /// What it adds (`2 skills`, `hooks`, …), or why it was not loaded.
    pub outcome: Result<Vec<String>, String>,
    /// The parts of it that were left out, and why.
    pub warnings: Vec<String>,
    /// What it has that the harness does not use (LSP servers, output
    /// styles, …).
    pub ignored: Vec<String>,
    /// The settings it asks the user for (its `userConfig`).
    pub options: Vec<OptionSpec>,
    /// The keys of those the user has not set, which have no default.
    pub unconfigured: Vec<String>,
    /// Components the load policy left out (hooks, MCP servers, LSP servers,
    /// bin/, ...), even though the plugin has them.
    pub restricted: Vec<String>,
}

impl Plugin {
    fn failed(id: String, error: String) -> Self {
        Self {
            id,
            description: None,
            version: None,
            root: None,
            outcome: Err(error),
            warnings: Vec::new(),
            ignored: Vec::new(),
            options: Vec::new(),
            unconfigured: Vec::new(),
            restricted: Vec::new(),
        }
    }
}

/// A setting a plugin asks the user for, from its `userConfig`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionSpec {
    #[serde(skip)]
    pub key: String,
    pub title: Option<String>,
    pub description: Option<String>,
    /// `string`, `number`, `boolean`, `directory` or `file`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Kept in `~/.harness/plugins/secrets.json` rather than the settings,
    /// and out of text the model reads.
    #[serde(default)]
    pub sensitive: bool,
    pub default: Option<Value>,
    pub required: Option<bool>,
    #[serde(default)]
    pub multiple: bool,
    pub options: Option<Vec<String>>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl OptionSpec {
    fn parse(key: &str, raw: &Value) -> Result<Self, String> {
        let mut spec: Self =
            serde_json::from_value(raw.clone()).map_err(|e| format!("userConfig.{key}: {e}"))?;
        spec.key = key.to_string();
        if !matches!(
            spec.kind.as_str(),
            "string" | "boolean" | "number" | "directory" | "file"
        ) || (spec.multiple && spec.kind != "string")
            || (spec.kind != "number" && (spec.min.is_some() || spec.max.is_some()))
            || spec.min.zip(spec.max).is_some_and(|(a, b)| a > b)
            || spec.options.as_ref().is_some_and(|choices| {
                spec.kind != "string"
                    || spec.multiple
                    || spec.sensitive
                    || choices.is_empty()
                    || choices
                        .iter()
                        .any(|c| c.trim().is_empty() || c.chars().count() > 64)
            })
        {
            return Err(format!("userConfig.{key}: invalid type, options or bounds"));
        }
        if let Some(default) = &spec.default {
            spec.validate(default)?;
        }
        Ok(spec)
    }

    fn validate(&self, value: &Value) -> Result<(), String> {
        let valid = match self.kind.as_str() {
            "string" if self.multiple => value
                .as_array()
                .is_some_and(|values| values.iter().all(Value::is_string)),
            "string" => value.as_str().is_some_and(|s| {
                self.options
                    .as_ref()
                    .is_none_or(|v| v.iter().any(|c| c == s))
            }),
            "directory" | "file" => value.is_string(),
            "number" => value.as_f64().is_some_and(|n| {
                n.is_finite() && self.min.is_none_or(|m| n >= m) && self.max.is_none_or(|m| n <= m)
            }),
            "boolean" => value.is_boolean(),
            _ => false,
        };
        if !valid {
            return Err(format!(
                "invalid value for userConfig.{} (expected {}{})",
                self.key,
                self.kind,
                if self.multiple { " array" } else { "" }
            ));
        }
        Ok(())
    }
}

/// The enabled plugins, and the checkouts they came from.
#[derive(Debug, Clone, Default)]
pub struct Plugins {
    pub list: Vec<Plugin>,
    checkouts: Vec<Checkout>,
}

impl Plugins {
    /// Fetches the latest version of every marketplace and plugin fetched
    /// from git or npm (one pinned to a commit stays): a line on each. They
    /// apply at the next start, or after `/reload-plugins`.
    pub fn update(&self) -> Vec<Result<String, String>> {
        self.checkouts
            .iter()
            .map(|c| c.update().map_err(|e| format!("{}: {e}", c.label)))
            .collect()
    }

    /// The list as the desktop app shows it.
    pub fn to_json(&self) -> Value {
        let list = self.list.iter().map(|p| {
            json!({
                "id": p.id,
                "description": p.description,
                "version": p.version,
                "root": p.root.as_ref().map(|r| r.display().to_string()),
                "parts": p.outcome.as_ref().ok(),
                "error": p.outcome.as_ref().err(),
                "warnings": p.warnings,
                "ignored": p.ignored,
                "unconfigured": p.unconfigured,
                "restricted": p.restricted,
            })
        });
        Value::Array(list.collect())
    }
}

/// What the enabled plugins add, to go with the user's own.
#[derive(Debug, Default)]
pub struct Loaded {
    namespaces: BTreeMap<String, PathBuf>,
    pub plugins: Plugins,
    pub skills: Vec<Skill>,
    pub agents: Vec<AgentDef>,
    pub hooks: hooks::Config,
    pub mcp_servers: BTreeMap<String, ServerConfig>,
    /// Their language servers, as `plugin:<plugin>:<server>`.
    pub lsp_servers: BTreeMap<String, lsp::ServerConfig>,
    /// Their `bin/` directories, for the model's commands' `PATH`.
    pub bin_dirs: Vec<PathBuf>,
    /// The parts of plugins that were left out, as each plugin's
    /// `warnings` lists them, with the plugin's id.
    pub warnings: Vec<String>,
    /// What marketplaces with `autoUpdate` want fetched in the background.
    pub auto_update: Vec<Checkout>,
}

/// Takes `--plugin-dir DIR` (any number of them) out of the command line.
pub fn parse_flag(args: Vec<String>) -> Result<(Vec<PathBuf>, Vec<String>)> {
    let mut dirs = Vec::new();
    let mut rest = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--plugin-url" || arg.starts_with("--plugin-url=") {
            let url = arg
                .strip_prefix("--plugin-url=")
                .map(str::to_owned)
                .or_else(|| args.next())
                .ok_or_else(|| anyhow::anyhow!("--plugin-url needs a URL"))?;
            let hash = archive::digest(url.as_bytes());
            let source = if url.split('?').next().unwrap_or_default().ends_with(".zip") {
                Source::Archive {
                    url,
                    checksum: None,
                }
            } else {
                Source::Git {
                    url,
                    git_ref: None,
                    sha: None,
                    sparse: vec![],
                }
            };
            let checkout = Checkout {
                label: "inline plugin".into(),
                dir: home().join("inline").join(hash),
                source,
            };
            dirs.push(checkout.ensure().map_err(anyhow::Error::msg)?);
        } else if arg == "--plugin-dir" {
            let Some(dir) = args.next() else {
                bail!("--plugin-dir needs a directory")
            };
            dirs.push(PathBuf::from(dir));
        } else if let Some(dir) = arg.strip_prefix("--plugin-dir=") {
            dirs.push(PathBuf::from(dir));
        } else {
            rest.push(arg);
        }
    }
    Ok((dirs, rest))
}

/// `~/.harness/plugins`: the clones, the plugins' data directories, and
/// the sensitive answers to their settings.
pub fn home() -> PathBuf {
    match crate::util::harness_home() {
        Some(dir) => dir.join("plugins"),
        None => std::env::temp_dir().join("harness-plugins"),
    }
}

/// Which of a plugin's parts to load. The CLI loads everything; the desktop
/// loads only declarative components (skills, commands and agents) and
/// leaves out anything that runs processes or changes the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub skills: bool,
    pub commands: bool,
    pub agents: bool,
    pub hooks: bool,
    pub mcp_servers: bool,
    pub lsp_servers: bool,
    pub bin: bool,
}

impl Policy {
    pub const FULL: Self = Self {
        skills: true,
        commands: true,
        agents: true,
        hooks: true,
        mcp_servers: true,
        lsp_servers: true,
        bin: true,
    };
    /// Desktop: instructions and agent definitions only. Hooks, MCP and LSP
    /// servers and `bin/` stay off.
    pub const DESKTOP: Self = Self {
        skills: true,
        commands: true,
        agents: true,
        hooks: false,
        mcp_servers: false,
        lsp_servers: false,
        bin: false,
    };
}

impl Default for Policy {
    fn default() -> Self {
        Self::FULL
    }
}

/// Loads the plugins the settings enable, fetching what is missing, and
/// those in `dirs`. A plugin that cannot be loaded is listed with its
/// error; one that has parts the harness cannot use is loaded without them.
pub fn load(settings: &Settings, dirs: &[PathBuf]) -> Loaded {
    load_with_policy(settings, dirs, Policy::FULL)
}

/// Loads the enabled plugins under `policy`; parts the policy disallows are
/// skipped and recorded on each plugin's `restricted`.
pub fn load_with_policy(settings: &Settings, dirs: &[PathBuf], policy: Policy) -> Loaded {
    let personal =
        std::env::var_os("HOME").map(|h| Path::new(&h).join(".agents/plugins/marketplace.json"));
    load_mode(settings, dirs, &home(), personal.as_deref(), true, policy)
}

/// `personal` is Codex's personal marketplace, known by the name it gives
/// itself.
fn load_from(
    settings: &Settings,
    dirs: &[PathBuf],
    home: &Path,
    personal: Option<&Path>,
) -> Loaded {
    load_mode(settings, dirs, home, personal, true, Policy::FULL)
}

/// Normal startup never waits for network access. Explicit install,
/// update, reload and validation commands can fill a missing cache.
pub fn startup(settings: &Settings, dirs: &[PathBuf]) -> Loaded {
    startup_with_policy(settings, dirs, Policy::FULL)
}

/// Normal startup under `policy`: no network access, loading from the
/// plugin cache or local sources already present.
pub fn startup_with_policy(settings: &Settings, dirs: &[PathBuf], policy: Policy) -> Loaded {
    let personal =
        std::env::var_os("HOME").map(|h| Path::new(&h).join(".agents/plugins/marketplace.json"));
    load_mode(settings, dirs, &home(), personal.as_deref(), false, policy)
}

fn load_mode(
    settings: &Settings,
    dirs: &[PathBuf],
    home: &Path,
    personal: Option<&Path>,
    fetch: bool,
    policy: Policy,
) -> Loaded {
    let mut loaded = Loaded::default();
    let secrets = match read_secrets(home) {
        Ok(secrets) => secrets,
        Err(e) => {
            loaded.warnings.push(e.to_string());
            for (id, _) in settings.enabled_plugins.iter().filter(|(_, on)| **on) {
                loaded
                    .plugins
                    .list
                    .push(Plugin::failed(id.clone(), e.to_string()));
            }
            if !dirs.is_empty() {
                loaded
                    .plugins
                    .list
                    .push(Plugin::failed("inline".into(), e.to_string()));
            }
            return loaded;
        }
    };
    let context = Context {
        settings,
        home,
        personal,
        secrets,
        fetch,
        policy,
    };
    let mut catalogs: BTreeMap<String, Result<Catalog, String>> = BTreeMap::new();
    for id in settings
        .enabled_plugins
        .iter()
        .filter(|(_, on)| **on)
        .map(|(id, _)| id)
    {
        let found = match id.rsplit_once('@') {
            None => Err("expected `<plugin>@<marketplace>`".to_string()),
            Some((name, market)) => {
                let catalog = catalogs.entry(market.to_string()).or_insert_with(|| {
                    let catalog = Catalog::open(market, &context);
                    if let Ok(catalog) = &catalog {
                        loaded.plugins.checkouts.extend(catalog.checkout.clone());
                        if catalog.auto_update {
                            loaded.auto_update.extend(catalog.checkout.clone());
                        }
                    }
                    catalog
                });
                match catalog {
                    Ok(catalog) => catalog
                        .locate(name, home)
                        .map(|found| (found, catalog.auto_update)),
                    Err(e) => Err(e.clone()),
                }
            }
        };
        let result = found.and_then(|((root, entry, checkout), auto_update)| {
            if auto_update {
                loaded.auto_update.extend(checkout.clone());
            }
            loaded.plugins.checkouts.extend(checkout);
            loaded.add(Some(id), &root, Some(&entry), &context)
        });
        if let Err(e) = result {
            loaded.plugins.list.push(Plugin::failed(id.clone(), e));
        }
    }
    for dir in dirs {
        match inline_roots(dir, home) {
            Ok(roots) => {
                for root in roots {
                    if let Err(e) = loaded.add(None, &root, None, &context) {
                        loaded
                            .plugins
                            .list
                            .push(Plugin::failed(format!("{}@inline", root.display()), e));
                    }
                }
            }
            Err(e) => loaded.plugins.list.push(Plugin::failed(
                format!("{}@inline", dir.display()),
                e.to_string(),
            )),
        }
    }
    loaded
}

fn inline_roots(dir: &Path, home: &Path) -> anyhow::Result<Vec<PathBuf>> {
    if dir.is_file()
        && dir
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return inline_roots(&archive::local(dir, home)?, home);
    }
    let plugin = |root: &Path| {
        MANIFEST_FILES.iter().any(|file| root.join(file).is_file())
            || [
                "plugin.json",
                "skills",
                "agents",
                "commands",
                "hooks",
                ".mcp.json",
                "SKILL.md",
                ".lsp.json",
            ]
            .iter()
            .any(|p| root.join(p).exists())
    };
    if !dir.is_dir() || plugin(dir) {
        return Ok(vec![dir.to_owned()]);
    }
    let mut roots = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && plugin(&entry.path()) {
            roots.push(entry.path());
        }
    }
    if roots.is_empty() {
        roots.push(dir.to_owned());
    }
    roots.sort();
    Ok(roots)
}

/// What loading plugins goes by.
struct Context<'a> {
    settings: &'a Settings,
    home: &'a Path,
    personal: Option<&'a Path>,
    /// The sensitive answers to plugins' settings, by plugin id.
    secrets: Map<String, Value>,
    fetch: bool,
    policy: Policy,
}

/// Where the sensitive answers to plugins' settings are kept.
fn secrets_file(home: &Path) -> PathBuf {
    home.join("secrets.json")
}

/// The sensitive answers to plugins' settings: `{"<id>": {"<key>": value}}`.
fn read_secrets(home: &Path) -> anyhow::Result<Map<String, Value>> {
    let file = secrets_file(home);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => bail!("reading {}: {e}", file.display()),
    };
    let map: Map<String, Value> = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("invalid {} at line {}", file.display(), e.line()))?;
    if !map.values().all(Value::is_object) {
        bail!("expected an object of plugin answers in {}", file.display());
    }
    Ok(map)
}

/// A marketplace's `marketplace.json`.
struct Catalog {
    name: String,
    /// The directory holding `.claude-plugin/`, which relative plugin
    /// sources start from.
    root: PathBuf,
    plugins: Vec<Value>,
    /// `metadata.pluginRoot`: where plugins named by a bare name are.
    plugin_root: Option<String>,
    checkout: Option<Checkout>,
    auto_update: bool,
    /// The catalog file.
    file: PathBuf,
    fetch: bool,
    hosted: bool,
}

/// A plugin source fetched from elsewhere, and the plugin's directory in
/// it (for `git-subdir`, or Codex's `url` with a `path`).
struct FetchedSource {
    source: Source,
    path: Option<String>,
}

/// Whether `name` may name a marketplace (and a directory).
fn valid_marketplace_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

impl Catalog {
    fn open(name: &str, context: &Context) -> Result<Self, String> {
        if !valid_marketplace_name(name) {
            return Err(format!("invalid marketplace name `{name}`"));
        }
        let official = OFFICIAL.iter().find(|(known, _)| *known == name);
        let personal = context
            .personal
            .filter(|file| read_json(file).is_ok_and(|catalog| catalog["name"] == name));
        let (source, auto_update) = match (
            context.settings.extra_known_marketplaces.get(name),
            official,
            personal,
        ) {
            (Some(market), _, _) => (market.source.clone(), market.auto_update),
            (None, Some((_, repo)), _) => (
                MarketplaceSource::Github {
                    repo: repo.to_string(),
                    git_ref: None,
                    path: None,
                    sparse: vec![],
                },
                false,
            ),
            (None, None, Some(file)) => (
                MarketplaceSource::File {
                    path: file.display().to_string(),
                },
                false,
            ),
            (None, None, None) => {
                return Err(format!(
                    "unknown marketplace `{name}`: add it with `harness plugin marketplace add`, or declare it under \
                     `extraKnownMarketplaces`"
                ));
            }
        };
        let mut catalog = Self::read(
            name,
            &format!("marketplace {name}"),
            &source,
            context.home,
            context.fetch,
        )?;
        catalog.auto_update = auto_update;
        Ok(catalog)
    }

    /// The catalog of marketplace `name` from `source`, fetched into `home`
    /// if it comes from git; `label` names it in messages.
    fn read(
        name: &str,
        label: &str,
        source: &MarketplaceSource,
        home: &Path,
        fetch: bool,
    ) -> Result<Self, String> {
        let obtain = |source: Source, path: Option<&str>| {
            let checkout = Checkout {
                label: label.to_string(),
                dir: home.join("marketplaces").join(name),
                source,
            };
            let dir = checkout.obtain(fetch)?;
            let file = match path {
                Some(path) => inside(&dir, path)?,
                None => catalog_file(&dir)?,
            };
            Ok::<_, String>((file, Some(checkout)))
        };
        let (file, checkout) = match source {
            MarketplaceSource::Github {
                repo,
                git_ref,
                path,
                sparse,
            } => obtain(
                Source::Git {
                    url: github_url(repo),
                    git_ref: git_ref.clone(),
                    sha: None,
                    sparse: sparse.clone(),
                },
                path.as_deref(),
            )?,
            MarketplaceSource::Git {
                url,
                git_ref,
                path,
                sparse,
            } => obtain(
                Source::Git {
                    url: url.clone(),
                    git_ref: git_ref.clone(),
                    sha: None,
                    sparse: sparse.clone(),
                },
                path.as_deref(),
            )?,
            MarketplaceSource::Directory { path } => (catalog_file(&expand_home(path))?, None),
            MarketplaceSource::File { path } => (expand_home(path), None),
            MarketplaceSource::Url { url } => obtain(
                Source::Catalog { url: url.clone() },
                Some("marketplace.json"),
            )?,
            MarketplaceSource::Npm {
                package,
                version,
                registry,
            } => obtain(
                Source::Npm {
                    package: package.clone(),
                    version: version.clone(),
                    registry: registry.clone(),
                },
                None,
            )?,
            MarketplaceSource::Settings {
                name: declared,
                plugins,
                ..
            } => {
                if declared.as_deref().is_some_and(|declared| declared != name) {
                    return Err(format!("inline marketplace name differs from `{name}`"));
                }
                return Ok(Self {
                    name: name.into(),
                    root: PathBuf::new(),
                    plugins: plugins.clone(),
                    plugin_root: None,
                    checkout: None,
                    auto_update: false,
                    file: PathBuf::new(),
                    fetch,
                    hosted: true,
                });
            }
        };
        let catalog = read_json(&file)?;
        if !catalog["plugins"].is_array() {
            return Err(format!("{} has no plugin array", file.display()));
        }
        let root = catalog_root(&file);
        let hosted = matches!(source, MarketplaceSource::Url { .. });
        Ok(Self {
            name: name.to_string(),
            root,
            plugins: catalog["plugins"].as_array().cloned().unwrap_or_default(),
            plugin_root: catalog["metadata"]["pluginRoot"].as_str().map(String::from),
            checkout,
            auto_update: false,
            file,
            fetch,
            hosted,
        })
    }

    /// Plugin `name`: its directory, its entry, and the checkout it is in
    /// unless that is the marketplace's.
    fn locate(
        &self,
        name: &str,
        home: &Path,
    ) -> Result<(PathBuf, Value, Option<Checkout>), String> {
        let entry = self
            .plugins
            .iter()
            .find(|p| p["name"] == name)
            .ok_or_else(|| format!("marketplace `{}` has no plugin `{name}`", self.name))?;
        // A path in the marketplace: a string, or Codex's `local` source.
        let local = match &entry["source"] {
            Value::String(path) => Some(path.as_str()),
            Value::Object(source) if source.get("source").is_some_and(|s| s == "local") => Some(
                source
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or("plugin source needs `path`")?,
            ),
            _ => None,
        };
        let (root, checkout) = match (local, &entry["source"]) {
            (Some(_), _) if self.hosted => {
                return Err("a hosted or inline catalog needs remote plugin sources".into());
            }
            (Some(path), _) => {
                let bare = !path.contains('/') && path != ".";
                let path = match &self.plugin_root {
                    Some(plugin_root) if bare => {
                        format!("{}/{path}", plugin_root.trim_end_matches('/'))
                    }
                    _ => path.to_string(),
                };
                (inside(&self.root, &path)?, None)
            }
            (None, Value::Object(source)) => {
                let FetchedSource { source, path } = fetched_source(source)?;
                let checkout = Checkout {
                    label: format!("plugin {name}@{}", self.name),
                    dir: home.join("cache").join(&self.name).join(sanitize(name)),
                    source,
                };
                let dir = checkout.obtain(self.fetch)?;
                let root = match &path {
                    Some(path) => inside(&dir, path)?,
                    None => dir,
                };
                (root, Some(checkout))
            }
            _ => return Err("its marketplace entry has no valid `source`".into()),
        };
        if !root.is_dir() {
            return Err(format!("source path does not exist: {}", root.display()));
        }
        Ok((root, entry.clone(), checkout))
    }
}

fn fetched_source(source: &Map<String, Value>) -> Result<FetchedSource, String> {
    let field = |key: &str| source.get(key).and_then(Value::as_str).map(String::from);
    let required = |key: &str| field(key).ok_or_else(|| format!("plugin source needs `{key}`"));
    let (url, path) = match field("source").as_deref() {
        Some("command") => {
            let command = required("command")?;
            let timeout = source
                .get("timeout")
                .map_or(Some(60), Value::as_u64)
                .ok_or("invalid command timeout")?;
            let mode = field("mode").unwrap_or_else(|| "copy".into());
            if !(1..=600).contains(&timeout)
                || !matches!(mode.as_str(), "copy" | "link")
                || command.len() > 500
                || command.trim().is_empty()
                || command.contains("    ")
                || command.bytes().any(|c| !(32..=126).contains(&c))
            {
                return Err("invalid command, mode or timeout for command source".into());
            }
            return Ok(FetchedSource {
                source: Source::Command {
                    command,
                    timeout,
                    link: mode == "link",
                },
                path: None,
            });
        }
        Some("archive") => {
            let url = required("url")?;
            archive::public_url(&url).map_err(|e| e.to_string())?;
            let checksum = field("sha256");
            if source.contains_key("sha256")
                && !checksum
                    .as_ref()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err("expected 64 hexadecimal characters for sha256".into());
            }
            return Ok(FetchedSource {
                source: Source::Archive { url, checksum },
                path: None,
            });
        }
        Some("npm") => {
            let package = required("package")?;
            let source = Source::Npm {
                package,
                version: field("version"),
                registry: field("registry"),
            };
            return Ok(FetchedSource { source, path: None });
        }
        Some("github") => (github_url(&required("repo")?), None),
        // Codex's may name a directory in it.
        Some("url") => (required("url")?, field("path")),
        Some("git-subdir") => {
            let url = required("url")?;
            // `owner/repo` is GitHub's.
            let shorthand = !url.contains(':') && url.matches('/').count() == 1;
            (
                if shorthand { github_url(&url) } else { url },
                Some(required("path")?),
            )
        }
        Some(other) => {
            return Err(format!(
                "plugin source `{other}` is not supported (only relative paths, `local`, `github`, `url`, \
                 `git-subdir`, `archive`, `command` and `npm`)"
            ));
        }
        None => return Err("plugin source has no `source` type".into()),
    };
    Ok(FetchedSource {
        source: Source::Git {
            url,
            git_ref: field("ref"),
            sha: field("sha"),
            sparse: vec![],
        },
        path,
    })
}

fn github_url(repo: &str) -> String {
    format!("https://github.com/{repo}.git")
}

impl Loaded {
    /// Loads the plugin in `root`, with its marketplace `entry` (which
    /// stands in for a missing `plugin.json`), as `id` (else
    /// `<name>@inline`).
    fn add(
        &mut self,
        id: Option<&str>,
        root: &Path,
        entry: Option<&Value>,
        context: &Context,
    ) -> Result<(), String> {
        let root = std::path::absolute(root).map_err(|e| e.to_string())?;
        if !root.is_dir() {
            return Err(format!("{} is not a directory", root.display()));
        }
        let own = read_manifest(&root)?;
        let extra = entry.filter(|_| own.is_some());
        let mut manifest = own
            .or_else(|| entry.cloned())
            .unwrap_or_else(|| Value::Object(Map::new()));
        if !manifest.is_object() {
            return Err("expected a plugin manifest object".into());
        }
        if let Some(extra) = extra {
            let keys = [
                "commands",
                "skills",
                "agents",
                "hooks",
                "outputStyles",
                "themes",
            ];
            if extra["strict"] == false && keys.iter().any(|key| extra.get(key).is_some()) {
                return Err(
                    "conflicting manifests: strict=false with components in the marketplace entry"
                        .into(),
                );
            }
            for key in ["skills", "outputStyles", "themes"] {
                if !extra[key].is_null() {
                    let mut list = paths(&manifest[key]);
                    list.extend(paths(&extra[key]));
                    manifest[key] = Value::from(list);
                }
            }
        }
        let dir_name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = manifest["name"].as_str().map_or(dir_name, String::from);
        if name.is_empty()
            || name
                .chars()
                .any(|c| c == ':' || c == '@' || c == '/' || c.is_whitespace())
        {
            return Err(format!("invalid plugin name `{name}`"));
        }
        let id = id.map_or_else(|| format!("{name}@inline"), String::from);
        if let Some(first) = self.namespaces.get(&name) {
            return Err(format!(
                "duplicate plugin name `{name}` already loaded from {}; skipped {}",
                first.display(),
                root.display()
            ));
        }
        let data = context.home.join("data").join(sanitize(&id));
        let _ = std::fs::create_dir_all(&data);
        let (options, answers, unconfigured) = user_config(&manifest, &id, context)?;
        let dirs = PluginDirs {
            root: root.clone(),
            data,
            options: answers,
        };

        let mut warnings = Vec::new();
        if root.join("plugin.json").is_file()
            && !root.join(MANIFEST_FILES[0]).is_file()
            && !read_json(&root.join("plugin.json"))?["$schema"]
                .as_str()
                .is_some_and(|s| s.starts_with(AGENT_PLUGINS_SCHEMA))
        {
            warnings.push(
                "ignored root plugin.json: unrecognized or missing Agent Plugins $schema"
                    .to_string(),
            );
        }
        let policy = context.policy;
        let mut restricted = Vec::new();
        let mut language_servers = Loaded::default();
        let lsp_count = if policy.lsp_servers {
            language_servers.add_lsp_servers(&manifest, &name, &dirs, &mut warnings)?
        } else {
            if has_lsp_servers(&manifest, &root) {
                restricted.push("LSP servers".to_string());
            }
            0
        };
        self.lsp_servers.extend(language_servers.lsp_servers);
        self.namespaces.insert(name.clone(), root.clone());
        if !unconfigured.is_empty() {
            warnings.push(format!(
                "it needs settings it does not have ({}): run `harness plugin configure {id}`",
                unconfigured.join(", ")
            ));
        }
        let mut parts = Vec::new();
        let mut count = |n: usize, what: &str| {
            if n > 0 {
                parts.push(format!("{n} {what}{}", if n == 1 { "" } else { "s" }));
            }
        };
        if policy.skills {
            let skills = self.add_skills(&manifest, &name, &dirs, &mut warnings);
            count(skills, "skill");
        } else if has_skills(&manifest, &root) {
            restricted.push("skills".to_string());
        }
        if policy.commands {
            let mut commands = self.add_commands(&manifest, &name, &dirs, &mut warnings);
            if let Some(entry) = extra.filter(|v| !v["commands"].is_null()) {
                commands += self.add_commands(entry, &name, &dirs, &mut warnings);
            }
            count(commands, "command");
        } else if has_commands(&manifest, &root) {
            restricted.push("commands".to_string());
        }
        if policy.agents {
            let mut agents = self.add_agents(&manifest, &name, &dirs, &mut warnings);
            if let Some(entry) = extra.filter(|v| !v["agents"].is_null()) {
                agents += self.add_agents(entry, &name, &dirs, &mut warnings);
            }
            count(agents, "agent");
        } else if has_agents(&manifest, &root) {
            restricted.push("agents".to_string());
        }
        if policy.mcp_servers {
            let servers = self.add_mcp_servers(&manifest, &name, &dirs, &mut warnings);
            count(servers, "MCP server");
        } else if has_mcp_servers(&manifest, &root) {
            restricted.push("MCP servers".to_string());
        }
        if policy.lsp_servers {
            count(lsp_count, "LSP server");
        }
        if policy.hooks {
            let events = self.add_hooks(
                &name,
                &manifest,
                extra.and_then(|v| v.get("hooks")),
                &dirs,
                &mut warnings,
            );
            if !events.is_empty() {
                parts.push(format!("hooks ({})", events.join(", ")));
            }
        } else if has_hooks(&manifest, &root) {
            restricted.push("hooks".to_string());
        }
        if policy.bin && root.join("bin").is_dir() {
            self.bin_dirs.push(root.join("bin"));
            parts.push("bin/".into());
        } else if !policy.bin && root.join("bin").is_dir() {
            restricted.push("bin/".to_string());
        }
        if manifest.get("apps").is_some() || root.join(".app.json").is_file() {
            warnings
                .push("its apps (Codex's ChatGPT connectors) are not supported; left out".into());
        }
        self.warnings
            .extend(warnings.iter().map(|w| format!("plugin {id}: {w}")));
        self.plugins.list.push(Plugin {
            id,
            description: manifest["description"].as_str().map(String::from),
            version: manifest["version"].as_str().map(String::from),
            ignored: ignored_parts(&manifest, &root),
            root: Some(root),
            outcome: Ok(parts),
            warnings,
            options,
            unconfigured,
            restricted,
        });
        Ok(())
    }

    /// `skills/` and the manifest's `skills` directories, which add to it;
    /// without either, a `SKILL.md` in the plugin's root.
    fn add_skills(
        &mut self,
        manifest: &Value,
        name: &str,
        dirs: &PluginDirs,
        warnings: &mut Vec<String>,
    ) -> usize {
        let root = &dirs.root;
        let mut roots = vec![root.join("skills")];
        for path in paths(&manifest["skills"]) {
            match inside(root, &path) {
                Ok(dir) => roots.push(dir),
                Err(e) => warnings.push(e),
            }
        }
        if roots.len() == 1 && !roots[0].is_dir() && root.join("SKILL.md").is_file() {
            roots = vec![root.clone()];
        }
        let before = self.skills.len();
        let mut seen = std::collections::HashSet::new();
        for dir in roots.iter().filter(|d| {
            d.is_dir() && seen.insert(d.canonicalize().unwrap_or_else(|_| (*d).clone()))
        }) {
            let (skills, skipped) = skills::discover_in_plugin(dir, name, dirs);
            warnings.extend(skipped);
            for skill in skills {
                if !self.skills.iter().any(|s| s.name == skill.name) {
                    self.skills.push(skill);
                } else {
                    warnings.push(format!(
                        "duplicate skill `{}`; keeping the first",
                        skill.name
                    ));
                }
            }
        }
        self.skills.len() - before
    }

    /// `commands/`, or what the manifest's `commands` names instead: files,
    /// directories, or a map from name to a `source` file or `content`.
    fn add_commands(
        &mut self,
        manifest: &Value,
        name: &str,
        dirs: &PluginDirs,
        warnings: &mut Vec<String>,
    ) -> usize {
        let mut commands = Vec::new();
        match &manifest["commands"] {
            Value::Null => scan_commands(
                &dirs.root.join("commands"),
                name,
                dirs,
                &mut commands,
                warnings,
            ),
            Value::Object(map) => {
                for (command, spec) in map {
                    let full = format!("{name}:{command}");
                    let description = spec["description"].as_str();
                    let made = match (spec["source"].as_str(), spec["content"].as_str()) {
                        (Some(source), None) => inside(&dirs.root, source).and_then(|file| {
                            let mut skill = Skill::command(full, &file, Some(dirs.clone()))?;
                            if let Some(description) = description {
                                skill.description = description.to_string();
                            }
                            Ok(skill)
                        }),
                        (None, Some(content)) => Ok(Skill::inline(
                            full,
                            content,
                            description,
                            Some(dirs.clone()),
                        )),
                        _ => Err("needs one of `source` and `content`".into()),
                    };
                    match made {
                        Ok(skill) => commands.push(skill),
                        Err(e) => warnings.push(format!("command `{command}`: {e}")),
                    }
                }
            }
            listed => {
                for path in paths(listed) {
                    match inside(&dirs.root, &path) {
                        Ok(dir) if dir.is_dir() => {
                            scan_commands(&dir, name, dirs, &mut commands, warnings)
                        }
                        Ok(file) => match Skill::command(
                            format!("{name}:{}", stem(&file)),
                            &file,
                            Some(dirs.clone()),
                        ) {
                            Ok(skill) => commands.push(skill),
                            Err(e) => warnings.push(format!("{}: {e}", file.display())),
                        },
                        Err(e) => warnings.push(e),
                    }
                }
            }
        }
        let before = self.skills.len();
        for command in commands {
            if !self.skills.iter().any(|s| s.name == command.name) {
                self.skills.push(command);
            } else {
                warnings.push(format!(
                    "duplicate command `{}`; keeping the first",
                    command.name
                ));
            }
        }
        self.skills.len() - before
    }

    /// `agents/` (its subdirectories name the agents too), or the files the
    /// manifest's `agents` lists instead.
    fn add_agents(
        &mut self,
        manifest: &Value,
        name: &str,
        dirs: &PluginDirs,
        warnings: &mut Vec<String>,
    ) -> usize {
        let mut files = Vec::new();
        match &manifest["agents"] {
            Value::Null => markdown_files(&dirs.root.join("agents"), name, &mut files),
            listed => {
                for path in paths(listed) {
                    match inside(&dirs.root, &path) {
                        Ok(dir) if dir.is_dir() => markdown_files(&dir, name, &mut files),
                        Ok(file) => files.push((file, name.to_string())),
                        Err(e) => warnings.push(e),
                    }
                }
            }
        }
        let before = self.agents.len();
        for (file, prefix) in files {
            match subagent::plugin_def(&file, &prefix, dirs) {
                Ok(def) if !self.agents.iter().any(|a| a.name == def.name) => self.agents.push(def),
                Ok(def) => {
                    warnings.push(format!("duplicate agent `{}`; keeping the first", def.name))
                }
                Err(e) => warnings.push(format!("{}: {e}", file.display())),
            }
        }
        self.agents.len() - before
    }

    /// `hooks/hooks.json` and what the manifest's `hooks` adds: files or the
    /// events inline, either under a `hooks` key or not ([`hook_events`]).
    /// Returns the events.
    fn add_hooks(
        &mut self,
        name: &str,
        manifest: &Value,
        overrides: Option<&Value>,
        dirs: &PluginDirs,
        warnings: &mut Vec<String>,
    ) -> Vec<String> {
        let mut default = dirs.root.join("hooks/hooks.json");
        if !default.is_file() && dirs.root.join(".cursor-plugin/plugin.json").is_file() {
            for path in [
                "hooks/hooks-cursor.json",
                "hooks-cursor.json",
                ".cursor/hooks.json",
            ] {
                if let Ok(file) = inside(&dirs.root, path)
                    && file.is_file()
                {
                    default = file;
                    break;
                }
            }
        }
        let mut files = vec![default.clone()];
        let mut sets = Vec::new();
        if default.is_file() {
            match read_json(&default) {
                Ok(file) => sets.push(hook_events(&file).clone()),
                Err(e) => warnings.push(e),
            }
        }
        for item in items(&manifest["hooks"]) {
            match item {
                Value::String(path) => match inside(&dirs.root, path) {
                    Ok(file) if files.contains(&file) => {}
                    Ok(file) => {
                        match read_json(&file) {
                            Ok(file) => sets.push(hook_events(&file).clone()),
                            Err(e) => warnings.push(e),
                        }
                        files.push(file);
                    }
                    Err(e) => warnings.push(e),
                },
                inline => sets.push(hook_events(inline).clone()),
            }
        }
        if let Some(overrides) = overrides {
            let overrides = hook_events(overrides);
            if let Some(map) = overrides.as_object() {
                for set in &mut sets {
                    if let Some(old) = set.as_object_mut() {
                        old.retain(|key, _| !map.contains_key(key));
                    }
                }
                sets.push(overrides.clone());
            } else {
                warnings.push("expected an inline object for marketplace hooks".into());
            }
        }
        let mut events = Vec::new();
        for set in sets {
            for (event, groups) in hooks::plugin_hooks(&set, dirs, Some(name), warnings) {
                if !events.contains(&event.as_str().to_string()) {
                    events.push(event.as_str().to_string());
                }
                self.hooks.entry(event).or_default().extend(groups);
            }
        }
        events
    }

    /// `.mcp.json` and what the manifest's `mcpServers` adds (files or the
    /// servers inline; a later server replaces one of the same name), as
    /// `plugin:<plugin>:<server>`.
    fn add_mcp_servers(
        &mut self,
        manifest: &Value,
        name: &str,
        dirs: &PluginDirs,
        warnings: &mut Vec<String>,
    ) -> usize {
        let mut servers = Map::new();
        let default = dirs.root.join(".mcp.json");
        if default.is_file() {
            match read_json(&default) {
                Ok(file) => servers.extend(server_map(file)),
                Err(e) => warnings.push(e),
            }
        }
        let mut bundles = BTreeMap::new();
        for item in items(&manifest["mcpServers"]) {
            match item {
                Value::String(path) if path.ends_with(".mcpb") || path.ends_with(".dxt") => {
                    match bundle(dirs, path) {
                        Ok((server, config, root)) => {
                            bundles.insert(server.clone(), root);
                            servers.insert(server, config);
                        }
                        Err(e) => warnings.push(format!("MCP bundle {path}: {e}; left out")),
                    }
                }
                Value::String(path) => {
                    match inside(&dirs.root, path).and_then(|file| read_json(&file)) {
                        Ok(file) => servers.extend(server_map(file)),
                        Err(e) => warnings.push(e),
                    }
                }
                inline => servers.extend(server_map(inline.clone())),
            }
        }
        let mut count = 0;
        for (server, mut config) in servers {
            let base = bundles.get(&server).unwrap_or(&dirs.root);
            let absolute = config
                .get("cwd")
                .and_then(Value::as_str)
                .is_some_and(|s| Path::new(s).is_absolute());
            expand_strings(&mut config, dirs);
            let Some(fields) = config.as_object_mut() else {
                warnings.push(format!(
                    "MCP server `{server}`: expected an object; left out"
                ));
                continue;
            };
            // Codex's keys: a server it turned off stays off, and its token
            // and headers become `headers`, whose `${VAR}` is read on connecting.
            if fields.get("enabled") == Some(&Value::Bool(false)) {
                warnings.push(format!(
                    "MCP server `{server}` is turned off (`enabled: false`); left out"
                ));
                continue;
            }
            let mut headers = Map::new();
            if let Some(var) = fields.get("bearer_token_env_var").and_then(Value::as_str) {
                headers.insert("Authorization".into(), format!("Bearer ${{{var}}}").into());
            }
            for (header, var) in fields
                .get("env_http_headers")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                headers.insert(
                    header.clone(),
                    format!("${{{}}}", var.as_str().unwrap_or_default()).into(),
                );
            }
            for (header, value) in fields
                .get("http_headers")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                headers.insert(header.clone(), value.clone());
            }
            if !headers.is_empty() {
                let own = fields
                    .entry("headers")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(own) = own.as_object_mut() {
                    for (header, value) in headers {
                        own.entry(header).or_insert(value);
                    }
                }
            }
            // The rest of what the harness has no field for: what describes
            // the server, the variables it may see (it sees them all) and
            // timeouts (the harness has its own) go without a word; any
            // other key is reported, and the server runs without it.
            const QUIET: [&str; 13] = [
                "note",
                "description",
                "title",
                "icons",
                "_meta",
                "env_vars",
                "startup_timeout_sec",
                "tool_timeout_sec",
                "timeout",
                "enabled",
                "bearer_token_env_var",
                "env_http_headers",
                "http_headers",
            ];
            let unknown: Vec<String> = fields
                .keys()
                .filter(|key| !ServerConfig::FIELDS.contains(&key.as_str()))
                .cloned()
                .collect();
            for key in &unknown {
                fields.remove(key);
            }
            let unused: Vec<String> = unknown
                .iter()
                .filter(|key| !QUIET.contains(&key.as_str()))
                .map(|key| format!("`{key}`"))
                .collect();
            if !unused.is_empty() {
                warnings.push(format!(
                    "MCP server `{server}`: {} not used",
                    unused.join(", ")
                ));
            }
            // A directory in the plugin, which a `./` command starts from too.
            // Joined without their `.` parts.
            let join = |dir: &Path, path: &str| dir.join(path).components().collect::<PathBuf>();
            if let Some(raw) = fields.get("cwd").and_then(Value::as_str) {
                let Ok(path) = crate::util::checked_env(raw) else {
                    warnings.push(format!(
                        "MCP server `{server}`: missing variable in cwd `{raw}`; left out"
                    ));
                    continue;
                };
                let cwd = join(base, &path);
                if absolute
                    || cwd.components().any(|c| matches!(c, Component::ParentDir))
                    || !cwd.is_dir()
                    || !cwd
                        .canonicalize()
                        .is_ok_and(|c| base.canonicalize().is_ok_and(|r| c.starts_with(r)))
                {
                    warnings.push(format!("MCP server `{server}`: cwd must be an existing directory inside the plugin; left out"));
                    continue;
                }
                if let Some(command) = fields
                    .get("command")
                    .and_then(Value::as_str)
                    .filter(|c| c.starts_with("./"))
                {
                    fields.insert(
                        "command".into(),
                        join(&cwd, command).display().to_string().into(),
                    );
                }
                fields.insert("cwd".into(), cwd.display().to_string().into());
            }
            if config.get("command").is_some() {
                let env = config
                    .as_object_mut()
                    .unwrap()
                    .entry("env")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(env) = env.as_object_mut() {
                    for (key, value) in dirs.env() {
                        env.entry(key).or_insert(Value::String(value));
                    }
                }
            }
            match serde_json::from_value::<ServerConfig>(config) {
                Ok(config) => {
                    if let Err(e) = config.validate() {
                        warnings.push(format!("MCP server `{server}`: {e}; left out"));
                        continue;
                    }
                    self.mcp_servers
                        .insert(format!("plugin:{name}:{server}"), config);
                    count += 1;
                }
                Err(e) => warnings.push(format!("MCP server `{server}`: {e}; left out")),
            }
        }
        count
    }
}

/// A desktop extension is a ZIP with a manifest at the root. Its own
/// directory, not the enclosing plugin's, is the base for the entry point.
fn bundle(dirs: &PluginDirs, path: &str) -> anyhow::Result<(String, Value, PathBuf)> {
    let file = inside(&dirs.root, path).map_err(anyhow::Error::msg)?;
    let root = archive::local(&file, &dirs.data)?;
    let manifest = read_json(&root.join("manifest.json")).map_err(anyhow::Error::msg)?;
    let server = &manifest["server"];
    let mut config = server["mcp_config"].clone();
    if config.is_null() {
        let entry = server["entry_point"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing server.entry_point"))?;
        let entry = inside(&root, entry).map_err(anyhow::Error::msg)?;
        config = match server["type"].as_str() {
            Some("node") => json!({"command":"node","args":[entry]}),
            Some("python") => json!({"command":"python3","args":[entry]}),
            Some("binary") => json!({"command":entry}),
            _ => bail!("unsupported bundle runtime without server.mcp_config"),
        };
    }
    let fields = config
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("expected server.mcp_config object"))?;
    if let Some(Value::Object(overrides)) = fields.remove("platform_overrides") {
        let key = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            os => os,
        };
        if let Some(Value::Object(extra)) = overrides.get(key) {
            fields.extend(extra.clone());
        }
    }
    fields.entry("cwd").or_insert(Value::from("."));
    fn replace(value: &mut Value, root: &str) {
        match value {
            Value::String(s) => *s = s.replace("${__dirname}", root),
            Value::Array(items) => items.iter_mut().for_each(|v| replace(v, root)),
            Value::Object(map) => map.values_mut().for_each(|v| replace(v, root)),
            _ => {}
        }
    }
    if let Some(Value::String(dir)) = fields.get_mut("cwd") {
        *dir = dir.replacen("${__dirname}", ".", 1);
    }
    replace(&mut config, &root.to_string_lossy());
    let name = manifest["name"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| stem(&file));
    Ok((name, config, root))
}

/// The settings a plugin's manifest asks for (`userConfig`), the answers
/// to them (the user's, else the defaults), and the keys of those with
/// neither.
type UserConfig = (Vec<OptionSpec>, Vec<PluginOption>, Vec<String>);

fn user_config(manifest: &Value, id: &str, context: &Context) -> Result<UserConfig, String> {
    let (mut specs, mut answers, mut unconfigured) = (Vec::new(), Vec::new(), Vec::new());
    let Some(declared) = manifest.get("userConfig") else {
        return Ok((specs, answers, unconfigured));
    };
    let declared = declared.as_object().ok_or("userConfig must be an object")?;
    let saved = context.settings.plugin_configs.get(id).map(|c| &c.options);
    let secrets = context.secrets.get(id).and_then(Value::as_object);
    for (key, spec) in declared {
        let option = OptionSpec::parse(key, spec)?;
        let stored = if option.sensitive {
            secrets.and_then(|s| s.get(key))
        } else {
            saved.and_then(|s| s.get(key))
        };
        if let Some(stored) = stored {
            option.validate(stored)?;
        }
        match stored.or(option.default.as_ref()) {
            Some(value) => answers.push(PluginOption {
                key: key.clone(),
                value: option_text(value),
                sensitive: option.sensitive,
            }),
            None if spec["required"] == false => {
                answers.push(PluginOption {
                    key: key.clone(),
                    value: String::new(),
                    sensitive: option.sensitive,
                });
            }
            None => unconfigured.push(key.clone()),
        }
        specs.push(option);
    }
    Ok((specs, answers, unconfigured))
}

/// A setting's value as it is put into text: a string as it is.
fn option_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// What the plugin has that the harness does not use.
fn ignored_parts(manifest: &Value, root: &Path) -> Vec<String> {
    let mut ignored = Vec::new();
    for (key, default, what) in [
        ("outputStyles", "output-styles", "output styles"),
        ("monitors", "monitors/monitors.json", "monitors"),
        ("channels", "", "channels"),
        ("themes", "themes", "themes"),
        ("workflows", "workflows", "workflows"),
    ] {
        if !manifest[key].is_null() || (!default.is_empty() && root.join(default).exists()) {
            ignored.push(what.to_string());
        }
    }
    if root.join("settings.json").is_file() {
        ignored.push("default settings (settings.json)".into());
    }
    let dependencies: Vec<String> = match &manifest["dependencies"] {
        Value::Object(map) => map.keys().cloned().collect(),
        list => items(list)
            .into_iter()
            .filter_map(|d| d.as_str().or(d["name"].as_str()).map(String::from))
            .collect(),
    };
    if !dependencies.is_empty() {
        ignored.push(format!(
            "dependencies, which are not installed with it ({})",
            dependencies.join(", ")
        ));
    }
    ignored
}

impl Loaded {
    /// `.lsp.json` and what the manifest's `lspServers` adds (files or the
    /// servers inline), as `plugin:<plugin>:<server>`.
    fn add_lsp_servers(
        &mut self,
        manifest: &Value,
        name: &str,
        dirs: &PluginDirs,
        warnings: &mut Vec<String>,
    ) -> Result<usize, String> {
        let mut servers = Map::new();
        let default = dirs.root.join(".lsp.json");
        if default.is_file() {
            match read_json(&default) {
                Ok(Value::Object(file)) => servers.extend(file),
                Ok(_) => warnings.push(format!(
                    "{}: expected an object of servers",
                    default.display()
                )),
                Err(e) => warnings.push(e),
            }
        }
        for item in items(&manifest["lspServers"]) {
            match item {
                Value::String(path) => {
                    match inside(&dirs.root, path).and_then(|file| read_json(&file)) {
                        Ok(Value::Object(file)) => servers.extend(file),
                        Ok(_) => warnings.push(format!("{path}: expected an object of servers")),
                        Err(e) => warnings.push(e),
                    }
                }
                Value::Object(inline) => servers.extend(inline.clone()),
                _ => warnings.push("lspServers: expected a path or an object of servers".into()),
            }
        }
        let mut count = 0;
        for (server, mut config) in servers {
            expand_strings(&mut config, dirs);
            match lsp::ServerConfig::from_json(&config) {
                Ok(mut config) => {
                    for (key, value) in dirs.env() {
                        config.env.entry(key).or_insert(value);
                    }
                    self.lsp_servers
                        .insert(format!("plugin:{name}:{server}"), config);
                    count += 1;
                }
                Err(e) if e.contains("unknown field") => {
                    return Err(format!("LSP server `{server}`: {e}"));
                }
                Err(e) => warnings.push(format!("LSP server `{server}`: {e}; left out")),
            }
        }
        Ok(count)
    }
}

/// Commands in `dir` and below: `<prefix>:<subdirectory>:<file name>`.
fn scan_commands(
    dir: &Path,
    prefix: &str,
    plugin: &PluginDirs,
    out: &mut Vec<Skill>,
    warnings: &mut Vec<String>,
) {
    let mut files = Vec::new();
    markdown_files(dir, prefix, &mut files);
    for (file, prefix) in files {
        match Skill::command(scoped(&prefix, &stem(&file)), &file, Some(plugin.clone())) {
            Ok(skill) => out.push(skill),
            Err(e) => warnings.push(format!("{}: {e}", file.display())),
        }
    }
}

/// A manifest value that is one item or an array of them.
fn items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Null => Vec::new(),
        Value::Array(items) => items.iter().collect(),
        item => vec![item],
    }
}

/// A manifest value that is one path or an array of them.
fn paths(value: &Value) -> Vec<String> {
    items(value)
        .into_iter()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect()
}

/// Whether a plugin has skills: `skills/`, `SKILL.md` in its root, or the
/// manifest's `skills` list is non-empty.
fn has_skills(manifest: &Value, root: &Path) -> bool {
    !paths(&manifest["skills"]).is_empty()
        || root.join("skills").is_dir()
        || root.join("SKILL.md").is_file()
}

/// Whether a plugin has commands: `commands/` or a non-empty manifest list.
fn has_commands(manifest: &Value, root: &Path) -> bool {
    !manifest["commands"].is_null() && manifest["commands"] != json!([])
        || root.join("commands").is_dir()
}

/// Whether a plugin has agents: `agents/` (with Markdown files) or a
/// non-empty manifest list.
fn has_agents(manifest: &Value, root: &Path) -> bool {
    if !manifest["agents"].is_null() && manifest["agents"] != json!([]) {
        return true;
    }
    let mut files = Vec::new();
    skills::markdown_files(&root.join("agents"), "", &mut files);
    !files.is_empty()
}

/// Whether a plugin has MCP servers: `.mcp.json` or a non-empty
/// `mcpServers` manifest value.
fn has_mcp_servers(manifest: &Value, root: &Path) -> bool {
    root.join(".mcp.json").is_file()
        || (!manifest["mcpServers"].is_null() && manifest["mcpServers"] != json!([]))
}

/// Whether a plugin has LSP servers: `.lsp.json` or a non-empty
/// `lspServers` manifest value.
fn has_lsp_servers(manifest: &Value, root: &Path) -> bool {
    root.join(".lsp.json").is_file()
        || (!manifest["lspServers"].is_null() && manifest["lspServers"] != json!([]))
}

/// Whether a plugin has hooks: `hooks/hooks.json` (or Cursor's variants) or
/// a non-empty `hooks` manifest value.
fn has_hooks(manifest: &Value, root: &Path) -> bool {
    if !manifest["hooks"].is_null()
        && manifest["hooks"] != json!([])
        && manifest["hooks"] != json!({})
    {
        return true;
    }
    [
        "hooks/hooks.json",
        "hooks/hooks-cursor.json",
        "hooks-cursor.json",
        ".cursor/hooks.json",
    ]
    .iter()
    .any(|path| root.join(path).is_file())
}

/// The events of a hooks file or of a manifest's inline `hooks`: under a
/// `hooks` key (Claude Code's files, Codex's inline hooks too) or the
/// object itself (Claude Code's inline hooks). No event is called `hooks`.
fn hook_events(config: &Value) -> &Value {
    match &config["hooks"] {
        events @ Value::Object(_) => events,
        _ => config,
    }
}

/// The servers in an MCP config: its `mcpServers`, or the file itself
/// without that wrapper.
fn server_map(config: Value) -> Map<String, Value> {
    match config {
        Value::Object(mut map) => match map.remove("mcpServers") {
            Some(Value::Object(servers)) => servers,
            _ => map,
        },
        _ => Map::new(),
    }
}

/// `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}` replaced in every
/// string in `value`.
fn expand_strings(value: &mut Value, plugin: &PluginDirs) {
    match value {
        Value::String(s) => *s = plugin.expand(s),
        Value::Array(items) => items.iter_mut().for_each(|v| expand_strings(v, plugin)),
        Value::Object(map) => map.values_mut().for_each(|v| expand_strings(v, plugin)),
        _ => {}
    }
}

/// `path` in `root`, refusing an absolute path or one with `..`.
fn inside(root: &Path, path: &str) -> Result<PathBuf, String> {
    let relative = Path::new(path);
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!("path `{path}` leaves the plugin's directory"));
    }
    let path = root.join(relative);
    if path.exists()
        && !path
            .canonicalize()
            .is_ok_and(|p| root.canonicalize().is_ok_and(|r| p.starts_with(r)))
    {
        return Err(format!(
            "path `{}` leaves the plugin's directory",
            path.display()
        ));
    }
    Ok(path)
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// The catalog in marketplace directory `dir`, in whichever usual place.
fn catalog_file(dir: &Path) -> Result<PathBuf, String> {
    let found = CATALOG_FILES
        .iter()
        .map(|f| dir.join(f))
        .find(|f| f.is_file());
    found.ok_or_else(|| format!("{} has no {}", dir.display(), CATALOG_FILES.join(" or ")))
}

/// The marketplace root of catalog `file`: the directory holding the usual
/// place it is in, else the one it is in.
fn catalog_root(file: &Path) -> PathBuf {
    let root = CATALOG_FILES
        .iter()
        .find_map(|layout| {
            let depth = Path::new(layout).components().count();
            file.ends_with(layout)
                .then(|| file.ancestors().nth(depth))
                .flatten()
        })
        .or_else(|| file.parent())
        .unwrap_or(Path::new("."));
    std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf())
}

/// The plugin's manifest, if it has one: Claude Code's, an Agent Plugins
/// `plugin.json` at the root (Codex's portable format, as Claude Code's
/// shape), or Codex's or Cursor's, which have Claude Code's shape already.
fn read_manifest(root: &Path) -> Result<Option<Value>, String> {
    let file = |f: &str| Some(root.join(f)).filter(|f| f.is_file());
    if let Some(file) = file(MANIFEST_FILES[0]) {
        return read_json(&file).map(Some);
    }
    if let Some(portable) = file("plugin.json") {
        let manifest = read_json(&portable)?;
        if manifest["$schema"]
            .as_str()
            .is_some_and(|s| s.starts_with(AGENT_PLUGINS_SCHEMA))
        {
            return Ok(Some(agent_plugin_manifest(root, manifest)?));
        }
    }
    match MANIFEST_FILES[1..].iter().find_map(|f| file(f)) {
        Some(file) => read_json(&file).map(Some),
        None => Ok(None),
    }
}

/// An Agent Plugins manifest as Claude Code's: skills in `skills/`, MCP
/// servers in `mcp.json`, and Codex's hooks from its `com.openai` extension,
/// else from a `.codex-plugin/plugin.json` beside it.
fn agent_plugin_manifest(root: &Path, manifest: Value) -> Result<Value, String> {
    let mut converted = Map::new();
    for key in ["name", "version", "description"] {
        if let Some(value) = manifest.get(key) {
            converted.insert(key.into(), value.clone());
        }
    }
    if root.join("mcp.json").is_file() {
        converted.insert("mcpServers".into(), "./mcp.json".into());
    }
    let extension = &manifest["extensions"]["com.openai"];
    let overlay = root.join(MANIFEST_FILES[1]);
    let extension = match extension.is_object() || !overlay.is_file() {
        true => extension.clone(),
        false => read_json(&overlay)?,
    };
    for key in ["hooks", "apps"] {
        if let Some(value) = extension.get(key).filter(|v| !v.is_null()) {
            converted.insert(key.into(), value.clone());
        }
    }
    Ok(Value::Object(converted))
}

fn read_json(file: &Path) -> Result<Value, String> {
    let text =
        std::fs::read_to_string(file).map_err(|e| format!("reading {}: {e}", file.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("parsing {}: {e}", file.display()))
}

/// A name as a directory name: `[A-Za-z0-9_-]`, anything else as `-`.
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}
