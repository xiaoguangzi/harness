//! `harness plugin …` (and the REPL's `/plugins …`): installing plugins,
//! adding marketplaces and answering plugins' settings, by editing the
//! settings file's `enabledPlugins`, `extraKnownMarketplaces` and
//! `pluginConfigs` (the sensitive answers go to
//! `~/.harness/plugins/secrets.json` instead). Changes apply at the next
//! start, or after `/reload-plugins`.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value, json};

use super::{
    Catalog, Context, Loaded, MarketplaceSource, OFFICIAL, OptionSpec, Plugin, home, read_json, read_secrets, sanitize,
    secrets_file, valid_marketplace_name,
};
use crate::settings::{self, Settings};

pub const USAGE: &str = "\
Usage: harness plugin <command>

Commands:
  list [--available]               The plugins in the settings; with --available, also what the
                                   known marketplaces offer
  install <plugin>@<marketplace>   Fetch a plugin, enable it and ask for the settings it needs
  uninstall <plugin>@<marketplace> Take it out of the settings and delete its files
                                   (--keep-data keeps its data directory)
  enable <plugin>@<marketplace>    Turn an installed plugin on
  disable <plugin>@<marketplace>   Turn it off, keeping it installed
  configure <plugin>@<marketplace> Answer the settings it asks for again
  validate PATH [--strict]         Check plugin files without starting tools or hooks
  update                           Fetch the latest version of every plugin and marketplace
  marketplace add <source> [--auto-update]
                                   Add a marketplace: owner/repo, a git URL (#ref picks a branch
                                   or tag), a directory or a marketplace.json; --auto-update
                                   fetches its latest in the background at each start
  marketplace remove <name>        Remove it, and the plugins installed from it
  marketplace list                 The marketplaces the harness knows

Changes apply at the next start, or after /reload-plugins in the REPL.
";

/// Asks the user a question, for a plugin's settings; `None` if there is
/// nobody to answer.
pub trait Ask {
    fn ask(&mut self, question: &str, secret: bool) -> Option<String>;
}

/// Asks on the terminal: the question on stderr, the answer from stdin,
/// not echoed if it is secret.
pub struct TerminalAsk;

/// Asks nothing: settings the answers do not cover stay as they are. A UI
/// collects the answers itself and passes them in, so it never prompts.
pub struct NoAsk;

impl Ask for NoAsk {
    fn ask(&mut self, _question: &str, _secret: bool) -> Option<String> {
        None
    }
}

impl Ask for TerminalAsk {
    fn ask(&mut self, question: &str, secret: bool) -> Option<String> {
        eprint!("{question}");
        let _ = std::io::stderr().flush();
        let terminal = std::io::stdin().is_terminal();
        let hidden = secret && terminal;
        if hidden && !stty("-echo") {
            eprintln!("could not turn off terminal echo; secret not read");
            return None;
        }
        let mut line = String::new();
        let read = std::io::stdin().lock().read_line(&mut line);
        if hidden {
            stty("echo");
        }
        // What was typed ended the line, unless it was hidden or piped in.
        if hidden || !terminal {
            eprintln!();
        }
        match read {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
        }
    }
}

fn stty(mode: &str) -> bool {
    std::process::Command::new("stty")
        .arg(mode)
        .stdin(std::fs::File::open("/dev/tty").map_or(std::process::Stdio::null(), Into::into))
        .status()
        .is_ok_and(|s| s.success())
}

/// Runs `harness plugin <args>`; returns what to print.
pub fn run(args: &[String], ask: &mut dyn Ask) -> Result<Vec<String>> {
    Manager::new().run(args, ask)
}

/// Where the commands act: the plugins' home, Codex's personal marketplace,
/// and the settings file (the configured one unless set, for tests).
pub struct Manager {
    home: PathBuf,
    personal: Option<PathBuf>,
    settings_file: Option<PathBuf>,
}

impl Manager {
    /// The manager of the real machine: the plugins' home and Codex's
    /// personal marketplace, acting on the configured settings file.
    pub fn new() -> Manager {
        let home = home();
        let personal =
            std::env::var_os("HOME").map(|h| Path::new(&h).join(".agents/plugins/marketplace.json"));
        Manager { home, personal, settings_file: None }
    }

    /// A manager acting on `settings_file` instead of the configured one,
    /// for tests.
    #[cfg(test)]
    fn for_tests(home: PathBuf, personal: Option<PathBuf>, settings_file: PathBuf) -> Manager {
        Manager { home, personal, settings_file: Some(settings_file) }
    }

    fn run(&self, args: &[String], ask: &mut dyn Ask) -> Result<Vec<String>> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match args.as_slice() {
            [] | ["help" | "-h" | "--help"] => Ok(USAGE.lines().map(String::from).collect()),
            ["list"] => self.list(false),
            ["list", "--available"] => self.list(true),
            ["install", id] => self.install(id, (&Map::new(), &Map::new()), ask),
            ["uninstall" | "remove", id] => self.uninstall(id, false),
            ["uninstall" | "remove", id, "--keep-data"] | ["uninstall" | "remove", "--keep-data", id] => {
                self.uninstall(id, true)
            }
            ["enable", id] => self.switch(id, true),
            ["disable", id] => self.switch(id, false),
            ["configure", id] => self.configure(id, (&Map::new(), &Map::new()), ask),
            ["update"] => self.update(),
            ["validate", path] => self.validate(path, false),
            ["validate", path, "--strict"] | ["validate", "--strict", path] => self.validate(path, true),
            ["marketplace", "add", source] => self.add_marketplace(source, false),
            ["marketplace", "add", source, "--auto-update"] | ["marketplace", "add", "--auto-update", source] => {
                self.add_marketplace(source, true)
            }
            ["marketplace", "remove" | "rm", name] => self.remove_marketplace(name),
            ["marketplace", "list"] | ["marketplace"] => self.list_marketplaces(),
            _ => bail!("unknown plugin command `{}`; see `harness plugin help`", args.join(" ")),
        }
    }

    fn settings(&self) -> Result<Settings> {
        match &self.settings_file {
            None => Settings::load(),
            Some(file) => Settings::parse(&std::fs::read_to_string(file).unwrap_or_default()),
        }
    }

    fn edit<T>(&self, change: impl FnOnce(&mut Map<String, Value>) -> Result<T>) -> Result<T> {
        match &self.settings_file {
            None => settings::edit(change),
            Some(file) => settings::edit_file(file, change),
        }
    }

    /// Serialize the pair, preserve unrelated entries, and roll back the
    /// secret update if validating or publishing the settings fails.
    fn edit_pair(&self, answers: impl IntoIterator<Item = (String, Map<String, Value>)>,
        change: impl FnOnce(&mut Map<String, Value>) -> Result<()>) -> Result<()> {
        let path = secrets_file(&self.home);
        let _lock = crate::util::file_lock(&path)?;
        let before = read_secrets(&self.home)?;
        let mut after = before.clone();
        for (id, values) in answers {
            if values.is_empty() { after.remove(&id); } else { after.insert(id, Value::Object(values)); }
        }
        let write = |values: &Map<String, Value>| -> Result<()> {
            let text = serde_json::to_string_pretty(values)? + "\n";
            settings::write_private(&path, &text).with_context(|| format!("writing {}", path.display()))
        };
        let mut published = false;
        let result = self.edit(|settings| {
            change(settings)?;
            if after != before {
                write(&after)?;
                published = true;
            }
            Ok(())
        });
        if result.is_err() && published { write(&before).context("restoring the previous plugin answers")?; }
        result
    }

    fn context<'a>(&'a self, settings: &'a Settings) -> Result<Context<'a>> {
        Ok(Context { settings, home: &self.home, personal: self.personal.as_deref(), secrets: read_secrets(&self.home)?, fetch: true })
    }

    /// Fetches plugin `id` from its marketplace and loads it, to see what
    /// it has.
    fn locate(&self, id: &str, settings: &Settings) -> Result<Plugin> {
        let (name, market) = split_id(id)?;
        let context = self.context(settings)?;
        let catalog = Catalog::open(market, &context).map_err(anyhow::Error::msg)?;
        let (root, entry, _) = catalog.locate(name, &self.home).map_err(anyhow::Error::msg)?;
        let mut loaded = Loaded::default();
        loaded.add(Some(id), &root, Some(&entry), &context).map_err(anyhow::Error::msg)?;
        Ok(loaded.plugins.list.remove(0))
    }

    fn list(&self, available: bool) -> Result<Vec<String>> {
        let settings = self.settings()?;
        let mut lines = Vec::new();
        if settings.enabled_plugins.is_empty() {
            lines.push("no plugins installed (harness plugin install <plugin>@<marketplace>)".to_string());
        }
        for (id, on) in &settings.enabled_plugins {
            let state = if *on { "enabled" } else { "disabled" };
            lines.push(format!("{} {id}  {state}", if *on { "●" } else { "○" }));
        }
        if !available {
            return Ok(lines);
        }
        let context = self.context(&settings)?;
        for name in self.marketplace_names(&settings) {
            lines.push(String::new());
            match Catalog::open(&name, &context) {
                Err(e) => lines.push(format!("{name}: {e}")),
                Ok(catalog) => {
                    lines.push(format!("{name} ({} plugins)", catalog.plugins.len()));
                    for entry in &catalog.plugins {
                        let plugin = entry["name"].as_str().unwrap_or("?");
                        let id = format!("{plugin}@{name}");
                        let mark = match settings.enabled_plugins.get(&id) {
                            Some(true) => " [enabled]",
                            Some(false) => " [disabled]",
                            None => "",
                        };
                        let description = entry["description"].as_str().map(|d| format!(": {d}")).unwrap_or_default();
                        lines.push(format!("  {id}{mark}{}", crate::util::ellipsize(&description, 100)));
                    }
                }
            }
        }
        Ok(lines)
    }

    /// The marketplaces the harness knows: the settings', the built-in
    /// ones, and Codex's personal one.
    fn marketplace_names(&self, settings: &Settings) -> Vec<String> {
        let mut names: Vec<String> = settings.extra_known_marketplaces.keys().cloned().collect();
        for (name, _) in OFFICIAL {
            if !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        }
        if let Some(name) =
            self.personal.as_deref().and_then(|f| read_json(f).ok()).and_then(|c| c["name"].as_str().map(String::from))
            && !names.contains(&name)
        {
            names.push(name);
        }
        names
    }

    /// Installs plugin `id`: fetches it, answers the settings it asks for
    /// from `preset` (the options and the sensitive answers a UI collected,
    /// by key) or by asking, enables it and saves what came of it.
    pub fn install(&self, id: &str, preset: Preset<'_>, ask: &mut dyn Ask) -> Result<Vec<String>> {
        let settings = self.settings()?;
        let (name, market) = split_id(id)?;
        let catalog = Catalog::open(market, &self.context(&settings)?).map_err(anyhow::Error::msg)?;
        if let Some(source) = catalog.plugins.iter().find(|p| p["name"] == name).and_then(|p| p["source"].as_object())
            && source.get("source").is_some_and(|v| v == "command")
        {
            let fetched = super::fetched_source(source).map_err(anyhow::Error::msg)?;
            let prompt = format!("Allow {id} to run `{}` to locate the plugin at install and update? [y/N] ",
                source["command"].as_str().unwrap_or_default());
            if !ask.ask(&prompt, false).is_some_and(|s| matches!(s.trim().to_lowercase().as_str(), "yes" | "y")) {
                bail!("command source not approved");
            }
            let checkout = super::Checkout { label: id.to_string(),
                dir: self.home.join("cache").join(market).join(sanitize(name)), source: fetched.source };
            checkout.approve().map_err(anyhow::Error::msg)?;
        }
        let plugin = self.locate(id, &settings)?;
        let mut lines = vec![describe("installed", &plugin)];
        let (options, secrets) = ask_options(&plugin, &settings, &self.home, preset, ask)?;
        self.edit_pair([(id.to_string(), secrets)], |s| {
            settings::object(s, "enabledPlugins").insert(id.to_string(), true.into());
            save_options(s, id, options);
            Ok(())
        })?;
        let plugin = self.locate(id, &self.settings()?)?;
        lines.extend(plugin.warnings.iter().map(|w| format!("  ! {w}")));
        lines.extend(plugin.ignored.iter().map(|w| format!("  - not used: {w}")));
        lines.push(format!("enabled {id}; it loads at the next start (or after /reload-plugins)"));
        Ok(lines)
    }

    pub fn uninstall(&self, id: &str, keep_data: bool) -> Result<Vec<String>> {
        let (name, market) = split_id(id)?;
        let settings = self.settings()?;
        if !settings.enabled_plugins.contains_key(id) {
            bail!("{id} is not installed");
        }
        self.edit_pair([(id.to_string(), Map::new())], |s| {
            settings::object(s, "enabledPlugins").remove(id);
            if let Some(Value::Object(configs)) = s.get_mut("pluginConfigs") {
                configs.remove(id);
            }
            Ok(())
        })?;
        let mut lines = vec![format!("uninstalled {id}")];
        let cache = self.home.join("cache").join(market).join(sanitize(name));
        if cache.is_dir() {
            super::fetch::retire(&cache)?;
        }
        let data = self.home.join("data").join(sanitize(id));
        if keep_data && data.is_dir() {
            lines.push(format!("kept its data in {}", data.display()));
        } else if data.is_dir() {
            std::fs::remove_dir_all(&data).with_context(|| format!("deleting {}", data.display()))?;
        }
        Ok(lines)
    }

    pub fn switch(&self, id: &str, on: bool) -> Result<Vec<String>> {
        split_id(id)?;
        if !self.settings()?.enabled_plugins.contains_key(id) {
            bail!("{id} is not installed; install it with `harness plugin install {id}`");
        }
        self.edit(|s| {
            settings::object(s, "enabledPlugins").insert(id.to_string(), on.into());
            Ok(())
        })?;
        Ok(vec![format!("{} {id}", if on { "enabled" } else { "disabled" })])
    }

    /// Answers the settings plugin `id` asks for again, from `preset` or by
    /// asking, and saves them.
    pub fn configure(&self, id: &str, preset: Preset<'_>, ask: &mut dyn Ask) -> Result<Vec<String>> {
        let settings = self.settings()?;
        let plugin = self.locate(id, &settings)?;
        if plugin.options.is_empty() {
            return Ok(vec![format!("{id} has no settings")]);
        }
        let (options, secrets) = ask_options(&plugin, &settings, &self.home, preset, ask)?;
        self.edit_pair([(id.to_string(), secrets)], |s| {
            save_options(s, id, options);
            Ok(())
        })?;
        Ok(vec![format!("saved the settings of {id}")])
    }

    fn validate(&self, path: &str, strict: bool) -> Result<Vec<String>> {
        let path = super::expand_home(path);
        let root = if path.file_name().is_some_and(|s| s == "plugin.json") {
            let parent = path.parent().unwrap_or(Path::new("."));
            if parent.file_name().is_some_and(|s| s.to_string_lossy().ends_with("-plugin")) {
                parent.parent().unwrap_or(parent)
            } else { parent }
        } else { &path };
        let tmp = tempfile::tempdir()?;
        let mut loaded = Loaded::default();
        let settings = Settings::default();
        let context = Context { settings: &settings, home: tmp.path(), personal: None, fetch: false, secrets: Map::new() };
        for root in super::inline_roots(root, tmp.path())? {
            loaded.add(None, &root, None, &context).map_err(anyhow::Error::msg)?;
        }
        let mut lines = Vec::new();
        for plugin in loaded.plugins.list {
            if plugin.outcome.as_ref().is_ok_and(Vec::is_empty) && plugin.ignored.is_empty()
                && plugin.root.as_ref().is_none_or(|p| super::read_manifest(p).ok().flatten().is_none()) {
                bail!("{} has neither manifest nor components", plugin.id);
            }
            lines.push(describe("validated", &plugin));
        }
        if strict && !loaded.warnings.is_empty() { bail!("{}", loaded.warnings.join("\n")); }
        lines.extend(loaded.warnings);
        Ok(lines)
    }

    pub fn update(&self) -> Result<Vec<String>> {
        let settings = self.settings()?;
        let loaded = super::load_from(&settings, &[], &self.home, self.personal.as_deref());
        let mut lines: Vec<String> = loaded.plugins.update().into_iter().map(|r| r.unwrap_or_else(|e| e)).collect();
        if lines.is_empty() {
            lines.push("no installed plugin or marketplace is fetched from git or npm".into());
        }
        Ok(lines)
    }

    pub fn add_marketplace(&self, spec: &str, auto_update: bool) -> Result<Vec<String>> {
        let source = parse_source(spec)?;
        let settings = self.settings()?;
        // Fetched under a name of its own first: the catalog names it.
        let staging = format!(".adding-{}", crate::util::random_token());
        let catalog = Catalog::read(&staging, "the marketplace", &source, &self.home, true).map_err(anyhow::Error::msg)?;
        let staged = self.home.join("marketplaces").join(&staging);
        let name = read_json(&catalog.file).ok().and_then(|c| c["name"].as_str().map(String::from)).unwrap_or_default();
        let result = (|| {
            if !valid_marketplace_name(&name) {
                bail!("the marketplace calls itself `{name}`, which cannot be a marketplace name");
            }
            if OFFICIAL.iter().any(|(known, _)| *known == name) {
                bail!("`{name}` is a marketplace the harness knows already");
            }
            if let Some(known) = settings.extra_known_marketplaces.get(&name)
                && known.source != source
            {
                bail!("a marketplace named `{name}` is added already, from elsewhere; remove it first");
            }
            if catalog.checkout.is_some() {
                let target = self.home.join("marketplaces").join(&name);
                super::fetch::publish(&staged, &target).with_context(|| format!("publishing {}", target.display()))?;
            }
            let mut entry = json!({"source": source_json(&source)});
            if auto_update {
                entry["autoUpdate"] = true.into();
            }
            self.edit(|s| {
                settings::object(s, "extraKnownMarketplaces").insert(name.clone(), entry);
                Ok(())
            })
        })();
        let _ = std::fs::remove_dir_all(&staged);
        result?;
        let names: Vec<&str> = catalog.plugins.iter().filter_map(|p| p["name"].as_str()).collect();
        let mut lines = vec![format!("added marketplace {name} with {} plugins", names.len())];
        if !names.is_empty() {
            lines.push(format!("  {}", crate::util::ellipsize(&names.join(", "), 300)));
            lines.push(format!("install one with `harness plugin install <plugin>@{name}`"));
        }
        Ok(lines)
    }

    pub fn remove_marketplace(&self, name: &str) -> Result<Vec<String>> {
        let settings = self.settings()?;
        if !settings.extra_known_marketplaces.contains_key(name) {
            bail!("no marketplace `{name}` in the settings");
        }
        let suffix = format!("@{name}");
        let installed: Vec<String> = settings.enabled_plugins.keys().filter(|id| id.ends_with(&suffix)).cloned().collect();
        self.edit_pair(installed.iter().map(|id| (id.clone(), Map::new())), |s| {
            settings::object(s, "extraKnownMarketplaces").remove(name);
            let enabled = settings::object(s, "enabledPlugins");
            for id in &installed {
                enabled.remove(id);
            }
            if let Some(Value::Object(configs)) = s.get_mut("pluginConfigs") {
                configs.retain(|id, _| !id.ends_with(&suffix));
            }
            Ok(())
        })?;
        super::fetch::retire(&self.home.join("marketplaces").join(name))?;
        let cache = self.home.join("cache").join(name);
        if cache.is_dir() {
            for entry in std::fs::read_dir(cache)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
                    super::fetch::retire(&entry.path())?;
                }
            }
        }
        let mut lines = vec![format!("removed marketplace {name}")];
        if !installed.is_empty() {
            lines.push(format!("and the plugins installed from it: {}", installed.join(", ")));
        }
        Ok(lines)
    }

    fn list_marketplaces(&self) -> Result<Vec<String>> {
        let settings = self.settings()?;
        let mut lines = Vec::new();
        for (name, market) in &settings.extra_known_marketplaces {
            let auto = if market.auto_update { ", updated automatically" } else { "" };
            lines.push(format!("{name}  {}{auto}", describe_source(&market.source)));
        }
        for (name, repo) in OFFICIAL.iter().filter(|(n, _)| !settings.extra_known_marketplaces.contains_key(*n)) {
            lines.push(format!("{name}  github {repo} (built in)"));
        }
        if let Some(file) = self.personal.as_deref()
            && let Ok(catalog) = read_json(file)
            && let Some(name) = catalog["name"].as_str()
        {
            lines.push(format!("{name}  {} (Codex's personal marketplace)", file.display()));
        }
        Ok(lines)
    }

    /// The installed plugins in the detail a UI shows them: what each adds
    /// or why it failed, and its settings with whether they are answered.
    /// Fetches what the settings enable but the cache does not hold.
    pub fn installed_json(&self) -> Result<Vec<Value>> {
        let settings = self.settings()?;
        let secrets = read_secrets(&self.home)?;
        let mut out = Vec::new();
        for (id, enabled) in &settings.enabled_plugins {
            let plugin = match self.locate(id, &settings) {
                Ok(plugin) => plugin,
                Err(e) => Plugin::failed(id.clone(), format!("{e:#}")),
            };
            out.push(plugin_json(&plugin, *enabled, &settings, &secrets));
        }
        Ok(out)
    }

    /// One plugin's detail, fetched from its marketplace: what installing
    /// it would add and the settings it asks for.
    pub fn details_json(&self, id: &str) -> Result<Value> {
        let settings = self.settings()?;
        let plugin = self.locate(id, &settings)?;
        let secrets = read_secrets(&self.home)?;
        let enabled = settings.enabled_plugins.get(id).copied().unwrap_or(false);
        Ok(plugin_json(&plugin, enabled, &settings, &secrets))
    }

    /// The marketplaces the harness knows, as a UI lists them.
    pub fn marketplaces_json(&self) -> Result<Vec<Value>> {
        let settings = self.settings()?;
        let mut out: Vec<Value> = settings
            .extra_known_marketplaces
            .iter()
            .map(|(name, market)| {
                json!({
                    "name": name,
                    "source": describe_source(&market.source),
                    "auto_update": market.auto_update,
                    "builtin": false,
                })
            })
            .collect();
        for (name, repo) in OFFICIAL.iter().filter(|(n, _)| !settings.extra_known_marketplaces.contains_key(*n)) {
            out.push(json!({"name": name, "source": format!("github {repo}"), "auto_update": false, "builtin": true}));
        }
        if let Some(file) = self.personal.as_deref()
            && let Ok(catalog) = read_json(file)
            && let Some(name) = catalog["name"].as_str()
        {
            out.push(json!({
                "name": name,
                "source": file.display().to_string(),
                "auto_update": false,
                "builtin": false,
                "personal": true,
            }));
        }
        Ok(out)
    }

    /// What each marketplace the harness knows offers, with what is
    /// installed from it. Fetches the git marketplaces' catalogs.
    pub fn available_json(&self) -> Result<Vec<Value>> {
        let settings = self.settings()?;
        self.marketplace_names(&settings).iter().map(|name| self.available_for(name)).collect()
    }

    /// What the marketplace `name` offers, with what is installed from it;
    /// its catalog is fetched if it comes from git, and an error is the
    /// marketplace's own.
    pub fn available_for(&self, name: &str) -> Result<Value> {
        let settings = self.settings()?;
        let context = self.context(&settings)?;
        match Catalog::open(name, &context) {
            Err(e) => Ok(json!({"name": name, "error": format!("{e:#}"), "plugins": []})),
            Ok(catalog) => {
                let plugins: Vec<Value> = catalog
                    .plugins
                    .iter()
                    .filter_map(|entry| {
                        let plugin = entry["name"].as_str()?;
                        let id = format!("{plugin}@{name}");
                        let state = settings.enabled_plugins.get(&id).copied();
                        Some(json!({
                            "id": id,
                            "name": plugin,
                            "description": entry["description"].as_str(),
                            "version": entry["version"].as_str(),
                            "category": entry["category"].as_str(),
                            "installed": state.is_some(),
                            "enabled": state,
                        }))
                    })
                    .collect();
                Ok(json!({"name": name, "plugins": plugins}))
            }
        }
    }
}

/// One plugin as a UI shows it. A sensitive answer's value never leaves;
/// only that it is set.
fn plugin_json(plugin: &Plugin, enabled: bool, settings: &Settings, secrets: &Map<String, Value>) -> Value {
    let saved = settings.plugin_configs.get(&plugin.id).map(|c| &c.options);
    let secret_answers = secrets.get(&plugin.id).and_then(Value::as_object);
    let options: Vec<Value> = plugin
        .options
        .iter()
        .map(|o| {
            let stored =
                if o.sensitive { secret_answers.and_then(|s| s.get(&o.key)) } else { saved.and_then(|s| s.get(&o.key)) };
            let mut value = json!({
                "key": o.key,
                "title": o.title,
                "description": o.description,
                "kind": o.kind,
                "sensitive": o.sensitive,
                "default": if o.sensitive { None } else { o.default.as_ref() },
                "multiple": o.multiple,
                "options": o.options,
                "min": o.min,
                "max": o.max,
                "configured": stored.is_some_and(|v| !v.is_null()),
            });
            if !o.sensitive
                && let Some(stored) = stored.filter(|value| !value.is_null())
            {
                value["value"] = stored.clone();
            }
            value
        })
        .collect();
    json!({
        "id": plugin.id,
        "enabled": enabled,
        "description": plugin.description,
        "version": plugin.version,
        "root": plugin.root.as_ref().map(|r| r.display().to_string()),
        "parts": plugin.outcome.as_ref().ok(),
        "error": plugin.outcome.as_ref().err(),
        "warnings": plugin.warnings,
        "ignored": plugin.ignored,
        "unconfigured": plugin.unconfigured,
        "options": options,
    })
}

/// `<plugin>@<marketplace>`, split.
fn split_id(id: &str) -> Result<(&str, &str)> {
    match id.rsplit_once('@') {
        Some((name, market)) if !name.is_empty() && valid_marketplace_name(market) => Ok((name, market)),
        _ => bail!("expected `<plugin>@<marketplace>`, not `{id}`"),
    }
}

/// A line saying what `plugin` is and adds.
fn describe(what: &str, plugin: &Plugin) -> String {
    let version = plugin.version.as_ref().map(|v| format!(" v{v}")).unwrap_or_default();
    let parts = match &plugin.outcome {
        Ok(parts) if parts.is_empty() => "nothing the harness can use".to_string(),
        Ok(parts) => parts.join(", "),
        Err(e) => e.clone(),
    };
    format!("{what} {}{version}: {parts}", plugin.id)
}

/// A marketplace source as `marketplace add` takes it: `owner/repo`, a git
/// URL, a directory or a catalog file; `#ref` after a repository picks a
/// branch or tag.
fn parse_source(spec: &str) -> Result<MarketplaceSource> {
    let path = super::expand_home(spec);
    if path.is_dir() {
        let path = std::path::absolute(&path)?;
        return Ok(MarketplaceSource::Directory { path: path.display().to_string() });
    }
    if path.is_file() {
        let path = std::path::absolute(&path)?;
        return Ok(MarketplaceSource::File { path: path.display().to_string() });
    }
    let (repo, git_ref) = match spec.split_once('#') {
        Some((repo, git_ref)) if !git_ref.is_empty() => (repo, Some(git_ref.to_string())),
        _ => (spec, None),
    };
    if spec.starts_with("https://") && reqwest::Url::parse(spec).is_ok_and(|url| url.path().ends_with(".json")) {
        return Ok(MarketplaceSource::Url { url: spec.into() });
    }
    let url_like = ["https://", "http://", "ssh://", "git://", "file://", "git@"].iter().any(|p| repo.starts_with(p));
    if url_like || repo.ends_with(".git") {
        return Ok(MarketplaceSource::Git { url: repo.to_string(), git_ref, path: None, sparse: vec![] });
    }
    let shorthand = repo.split('/').count() == 2
        && repo.split('/').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
    if shorthand {
        return Ok(MarketplaceSource::Github { repo: repo.to_string(), git_ref, path: None, sparse: vec![] });
    }
    bail!("`{spec}` is no directory, marketplace.json, git URL or GitHub owner/repo")
}

/// A source as the settings hold it.
fn source_json(source: &MarketplaceSource) -> Value {
    let mut value = json!(source);
    if let Value::Object(map) = &mut value {
        map.retain(|_, v| !v.is_null());
    }
    value
}

fn describe_source(source: &MarketplaceSource) -> String {
    let at = |git_ref: &Option<String>| git_ref.as_ref().map(|r| format!("#{r}")).unwrap_or_default();
    match source {
        MarketplaceSource::Github { repo, git_ref, .. } => format!("github {repo}{}", at(git_ref)),
        MarketplaceSource::Git { url, git_ref, .. } => format!("git {url}{}", at(git_ref)),
        MarketplaceSource::Url { url } => format!("url {url}"),
        MarketplaceSource::Settings { .. } => "inline settings".into(),
        MarketplaceSource::Npm { package, .. } => format!("npm {package}"),
        MarketplaceSource::Directory { path } => format!("directory {path}"),
        MarketplaceSource::File { path } => format!("file {path}"),
    }
}

/// Answers a request or the settings file already brings for a plugin's
/// settings, by key: the options and the sensitive answers. `install` and
/// `configure` take what it covers instead of asking.
pub type Preset<'a> = (&'a Map<String, Value>, &'a Map<String, Value>);

/// Asks for each of `plugin`'s settings, offering what is set now (or the
/// default); returns the answers for the settings file and the sensitive
/// ones, each as they all are now. An answer the preset holds is taken as
/// it is, without asking.
fn ask_options(plugin: &Plugin, settings: &Settings, home: &Path, preset: Preset<'_>, ask: &mut dyn Ask) -> Result<(Map<String, Value>, Map<String, Value>)> {
    let mut options = settings.plugin_configs.get(&plugin.id).map(|c| c.options.clone()).unwrap_or_default();
    let mut secrets = read_secrets(home)?.get(&plugin.id).and_then(Value::as_object).cloned().unwrap_or_default();
    if !plugin.options.is_empty() {
        eprintln!("{} asks for {} setting{}:", plugin.id, plugin.options.len(), if plugin.options.len() == 1 { "" } else { "s" });
    }
    // Apply the preset first, so its answers are used even when none need
    // to be asked for.
    for option in &plugin.options {
        let given = if option.sensitive { preset.1 } else { preset.0 };
        let Some(answer) = given.get(&option.key).filter(|value| !value.is_null()) else { continue };
        let store = if option.sensitive { &mut secrets } else { &mut options };
        option.validate(answer).map_err(anyhow::Error::msg)?;
        let mut value = answer.clone();
        // A browser cannot expand `~`, and the desktop app sends an absolute
        // path already, so a path answer is expanded here and stored as it
        // is asked: absolute.
        if matches!(option.kind.as_str(), "directory" | "file")
            && let Some(text) = value.as_str()
            && text.starts_with("~/")
        {
            value = json!(super::expand_home(text).display().to_string());
        }
        store.insert(option.key.clone(), value);
    }
    for option in &plugin.options {
        let given = if option.sensitive { preset.1 } else { preset.0 };
        if given.get(&option.key).is_some_and(|value| !value.is_null()) {
            continue;
        }
        let store = if option.sensitive { &mut secrets } else { &mut options };
        let current = store.get(&option.key).cloned().or_else(|| option.default.clone());
        let Some(value) = ask_option(option, current.as_ref(), ask) else { break };
        if let Some(value) = value {
            store.insert(option.key.clone(), value);
        }
    }
    Ok((options, secrets))
}

/// Asks for one setting: `Some(None)` keeps what it is, `None` if nobody
/// answers.
fn ask_option(option: &OptionSpec, current: Option<&Value>, ask: &mut dyn Ask) -> Option<Option<Value>> {
    let title = option.title.as_deref().unwrap_or(&option.key);
    if let Some(description) = &option.description {
        eprintln!("  {description}");
    }
    if let Some(choices) = &option.options { eprintln!("  choices: {}", choices.join(", ")); }
    if let Some(min) = option.min { eprintln!("  minimum: {min}"); }
    if let Some(max) = option.max { eprintln!("  maximum: {max}"); }
    if option.multiple { eprintln!("  enter a JSON array of strings"); }
    let shown = match current {
        Some(_) if option.sensitive => " [set; Enter keeps it]".to_string(),
        Some(value) => format!(" [{}; Enter keeps it]", super::option_text(value)),
        None => String::new(),
    };
    for _ in 0..3 {
        let answer = ask.ask(&format!("  {title} ({}){shown}: ", option.kind), option.sensitive)?;
        let answer = answer.trim();
        if answer.is_empty() {
            return Some(None);
        }
        let value = match option.kind.as_str() {
            "string" if option.multiple => serde_json::from_str(answer).ok(),
            "number" => answer.parse::<f64>().ok().filter(|n| n.is_finite()).map(|n| match n.fract() == 0.0 && n.abs() < 1e15 {
                true => json!(n as i64),
                false => json!(n),
            }),
            "boolean" => match answer.to_ascii_lowercase().as_str() {
                "y" | "yes" | "true" | "1" | "on" => Some(json!(true)),
                "n" | "no" | "false" | "0" | "off" => Some(json!(false)),
                _ => None,
            },
            "directory" | "file" => Some(json!(super::expand_home(answer).display().to_string())),
            _ => Some(json!(answer)),
        };
        match value.filter(|value| option.validate(value).is_ok()) {
            Some(value) => return Some(Some(value)),
            None => eprintln!("  that is not a {}", option.kind),
        }
    }
    Some(None)
}

/// Sets plugin `id`'s `options` in the settings (as JSON).
fn save_options(settings: &mut Map<String, Value>, id: &str, options: Map<String, Value>) {
    let configs = settings::object(settings, "pluginConfigs");
    if options.is_empty() {
        configs.remove(id);
    } else {
        configs.insert(id.to_string(), json!({"options": options}));
    }
    if configs.is_empty() {
        settings.remove("pluginConfigs");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::plugins::fetch::tests::repo;

    /// Answers questions from a list, and remembers them.
    struct Answers(Vec<&'static str>, Vec<String>);

    impl Ask for Answers {
        fn ask(&mut self, question: &str, _secret: bool) -> Option<String> {
            self.1.push(question.to_string());
            (!self.0.is_empty()).then(|| self.0.remove(0).to_string())
        }
    }

    fn run(m: &Manager, args: &str, ask: &mut dyn Ask) -> Result<Vec<String>> {
        let args: Vec<String> = args.split_whitespace().map(String::from).collect();
        m.run(&args, ask)
    }

    #[test]
    fn installs_configures_and_removes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let file = tmp.path().join("settings.json");
        std::fs::write(&file, r#"{"model": "gw/m"}"#).unwrap();
        let market = tmp.path().join("market");
        repo(&market, &[
            (
                ".claude-plugin/marketplace.json",
                r#"{"name": "team", "plugins": [{"name": "fmt", "source": "./fmt", "description": "Formats"}]}"#,
            ),
            (
                "fmt/.claude-plugin/plugin.json",
                r#"{"name": "fmt", "version": "1.0.0", "userConfig": {
                    "width": {"type": "number", "title": "Line width", "default": 80},
                    "token": {"type": "string", "sensitive": true},
                    "style": {"type": "string", "required": false}},
                    "monitors": "./monitors.json"}"#,
            ),
            ("fmt/commands/go.md", "Format with ${user_config.width} and ${user_config.token}\n"),
        ]);
        let m = Manager::for_tests(home.clone(), None, file.clone());
        let none = &mut Answers(Vec::new(), Vec::new());

        let url = format!("file://{}", market.display());
        let lines = run(&m, &format!("marketplace add {url}"), none).unwrap();
        assert_eq!(lines[0], "added marketplace team with 1 plugins");
        assert!(home.join("marketplaces/team/current").is_file());
        assert!(std::fs::read_dir(home.join("marketplaces")).unwrap().filter(|e| !e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.')).count() == 1, "no staging copy left");
        assert!(run(&m, &format!("marketplace add {url}"), none).is_ok(), "adding it again is fine");
        assert!(run(&m, "marketplace list", none).unwrap()[0].starts_with("team  git file://"));

        let ask = &mut Answers(vec!["100", "s3cret"], Vec::new());
        let lines = run(&m, "install fmt@team", ask).unwrap();
        assert_eq!(lines[0], "installed fmt@team v1.0.0: 1 command");
        assert!(lines.iter().any(|l| l.contains("not used: monitors")), "{lines:?}");
        assert!(ask.1[0].contains("Line width (number) [80; Enter keeps it]"), "{:?}", ask.1);
        let settings = Settings::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(settings.model.as_deref(), Some("gw/m"));
        assert!(settings.enabled_plugins["fmt@team"]);
        assert_eq!(settings.plugin_configs["fmt@team"].options["width"], 100);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("s3cret"), "secrets stay out of the settings");
        assert_eq!(read_secrets(&home).unwrap()["fmt@team"]["token"], "s3cret");

        // Loaded, the command gets the answers.
        let loaded = super::super::load_from(&settings, &[], &home, None);
        let plugin = &loaded.plugins.list[0];
        assert!(plugin.unconfigured.is_empty() && plugin.warnings.is_empty(), "{plugin:?}");
        let command = &loaded.skills[0];
        let dirs = command.plugin.as_ref().unwrap();
        assert_eq!(dirs.expand("${user_config.width} ${user_config.token}"), "100 s3cret");
        assert_eq!(dirs.expand_prompt("${user_config.width} ${user_config.token}"), "100 ${user_config.token}");
        assert!(dirs.env().contains(&("CLAUDE_PLUGIN_OPTION_TOKEN".into(), "s3cret".into())));

        assert_eq!(run(&m, "disable fmt@team", none).unwrap(), ["disabled fmt@team"]);
        assert!(run(&m, "list", none).unwrap()[0].contains("○ fmt@team  disabled"));
        assert!(run(&m, "enable nope@team", none).is_err());
        assert!(run(&m, "install nope@team", none).unwrap_err().to_string().contains("no plugin `nope`"));

        let lines = run(&m, "marketplace remove team", none).unwrap();
        assert_eq!(lines, ["removed marketplace team", "and the plugins installed from it: fmt@team"]);
        let settings = Settings::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!(settings.enabled_plugins.is_empty() && settings.extra_known_marketplaces.is_empty());
        assert!(settings.plugin_configs.is_empty());
        assert!(read_secrets(&home).unwrap().is_empty());
        assert!(!home.join("marketplaces/team/current").exists());
        assert!(plugin.root.as_ref().unwrap().is_dir(), "a running session still holds the files");
    }

    #[test]
    fn installs_with_preset_answers_and_lists_in_detail() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let file = tmp.path().join("settings.json");
        std::fs::write(&file, "{}").unwrap();
        let market = tmp.path().join("market");
        repo(&market, &[
            (
                ".claude-plugin/marketplace.json",
                r#"{"name": "team", "plugins": [{"name": "fmt", "source": "./fmt", "description": "Formats"}]}"#,
            ),
            (
                "fmt/.claude-plugin/plugin.json",
                r#"{"name": "fmt", "version": "1.0.0", "userConfig": {
                    "width": {"type": "number", "title": "Line width", "default": 80},
                    "token": {"type": "string", "sensitive": true},
                    "style": {"type": "string", "required": false}}}"#,
            ),
            ("fmt/commands/go.md", "Go\n"),
        ]);
        let m = Manager::for_tests(home.clone(), None, file.clone());
        let url = format!("file://{}", market.display());
        run(&m, &format!("marketplace add {url}"), &mut Answers(Vec::new(), Vec::new())).unwrap();

        // A UI's answers land without anyone being asked; the option the
        // answers do not cover stays unset.
        let options: Map<String, Value> = json!({"width": 120}).as_object().unwrap().clone();
        let secrets: Map<String, Value> = json!({"token": "s3cret"}).as_object().unwrap().clone();
        let lines = m.install("fmt@team", (&options, &secrets), &mut NoAsk).unwrap();
        assert!(lines[0].starts_with("installed fmt@team"), "{lines:?}");
        let settings = Settings::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(settings.plugin_configs["fmt@team"].options["width"], 120);
        assert!(!settings.plugin_configs["fmt@team"].options.contains_key("style"));
        assert_eq!(read_secrets(&home).unwrap()["fmt@team"]["token"], "s3cret");

        // The detail says what it adds and whether each setting is answered;
        // a sensitive answer's value never leaves.
        let details = m.details_json("fmt@team").unwrap();
        assert_eq!(details["id"], "fmt@team");
        assert_eq!(details["enabled"], true);
        assert_eq!(details["version"], "1.0.0");
        assert_eq!(details["parts"], json!(["1 command"]));
        let option = |key: &str| details["options"].as_array().unwrap().iter().find(|o| o["key"] == key).unwrap().clone();
        let token = option("token");
        assert_eq!(token["configured"], true);
        assert!(token.get("value").is_none());
        assert_eq!(option("width")["value"], 120);
        assert_eq!(option("style")["configured"], false);

        // The lists: installed, the marketplaces, and what one offers.
        let installed = m.installed_json().unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0]["id"], "fmt@team");
        let markets = m.marketplaces_json().unwrap();
        assert_eq!(markets[0]["name"], "team");
        assert_eq!(markets[0]["builtin"], false);
        let available = m.available_for("team").unwrap();
        let fmt = available["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "fmt@team").unwrap();
        assert_eq!(fmt["installed"], true);
        assert_eq!(fmt["enabled"], true);
        assert_eq!(fmt["description"], "Formats");

        // A disabled plugin is listed too, with its detail.
        run(&m, "disable fmt@team", &mut Answers(Vec::new(), Vec::new())).unwrap();
        let installed = m.installed_json().unwrap();
        assert_eq!(installed[0]["enabled"], false);
        let available = m.available_for("team").unwrap();
        let fmt = available["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "fmt@team").unwrap();
        assert_eq!(fmt["enabled"], false);
    }

    #[test]
    fn broken_secrets_and_bad_values_do_not_change_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let file = tmp.path().join("settings.json");
        let market = tmp.path().join("market");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(market.join("p/.claude-plugin")).unwrap();
        std::fs::write(market.join("p/.claude-plugin/plugin.json"), r#"{"name":"p","userConfig":{
            "n":{"type":"number","min":1,"max":4},
            "many":{"type":"string","multiple":true},
            "color":{"type":"string","options":["a","b"],"default":"a"}
        }}"#).unwrap();
        std::fs::write(&file, json!({"extraKnownMarketplaces":{"m":{"source":{"source":"directory","path":market}}}}).to_string()).unwrap();
        std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
        std::fs::write(market.join(".claude-plugin/marketplace.json"), r#"{"plugins":[{"name":"p","source":"p"}]}"#).unwrap();
        let manager = Manager::for_tests(home.clone(), None, file.clone());
        let before = std::fs::read(&file).unwrap();
        for bad in [json!({"n":5}), json!({"n":"NaN"}), json!({"many":[false]}), json!({"color":"x"})] {
            assert!(manager.install("p@m", (bad.as_object().unwrap(), &Map::new()), &mut NoAsk).is_err());
        }
        std::fs::write(secrets_file(&home), "{broken").unwrap();
        assert!(manager.install("p@m", (&Map::new(), &Map::new()), &mut NoAsk).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(std::fs::read_to_string(secrets_file(&home)).unwrap(), "{broken");
    }

    #[test]
    fn missing_settings_are_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("p");
        std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        std::fs::write(
            root.join(".claude-plugin/plugin.json"),
            r#"{"name": "p", "userConfig": {"key": {"type": "string", "sensitive": true}}, "outputStyles": "./styles"}"#,
        )
        .unwrap();
        let loaded = super::super::load_from(&Settings::default(), &[root], &tmp.path().join("home"), None);
        let plugin = &loaded.plugins.list[0];
        assert_eq!(plugin.unconfigured, ["key"]);
        assert_eq!(plugin.ignored, ["output styles"]);
        assert!(loaded.warnings[0].contains("run `harness plugin configure p@inline`"), "{:?}", loaded.warnings);
    }

    #[test]
    fn sources() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().display().to_string();
        assert_eq!(parse_source(&path).unwrap(), MarketplaceSource::Directory { path: path.clone() });
        let github = |repo: &str, git_ref: Option<&str>| MarketplaceSource::Github {
            sparse: vec![],
            repo: repo.into(),
            git_ref: git_ref.map(String::from),
            path: None,
        };
        assert_eq!(parse_source("org/plugins").unwrap(), github("org/plugins", None));
        assert_eq!(parse_source("org/plugins#v2").unwrap(), github("org/plugins", Some("v2")));
        let git = parse_source("https://git.example.com/x/y.git#main").unwrap();
        assert_eq!(git, MarketplaceSource::Git { url: "https://git.example.com/x/y.git".into(), git_ref: Some("main".into()), path: None, sparse: vec![] });
        assert!(parse_source("not a source").is_err());
        assert_eq!(source_json(&github("o/r", None)), json!({"source": "github", "repo": "o/r"}));
        assert!(split_id("a@b").is_ok() && split_id("ab").is_err() && split_id("@b").is_err());
    }
}
