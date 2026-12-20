//! Agent Skills: folders of instructions the model loads on demand.
//!
//! A skill is a directory containing a `SKILL.md` whose YAML frontmatter
//! gives a `name` and a `description`:
//!
//! ```markdown
//! ---
//! name: release-notes
//! description: Draft release notes from the git log. Use when asked for a changelog.
//! ---
//! 1. Run `git log --oneline <last-tag>..HEAD` ...
//! ```
//!
//! Only names and descriptions are put in front of the model up front (in
//! the `skill` tool's description). The body is loaded when the model calls
//! the tool, or when the user types `/<name>`; files the body refers to are
//! read with the ordinary tools, relative to the skill's directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use crate::extensions::hooks::{self, Hooks};
use crate::llm::Effort;
use crate::security::permissions::Rule;

use async_trait::async_trait;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::subagent::Forks;
use crate::tools::{Tool, ToolOutput, parse_input};

/// What a `!`command`` in a skill may print before it is cut.
const MAX_SHELL_OUTPUT: usize = 30_000;
/// How long it may run.
const SHELL_TIMEOUT_MS: u64 = 120_000;
/// Characters of a skill's description the `skill` tool lists.
const MAX_LISTED_DESCRIPTION: usize = 300;

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// The skill's directory; for a command, the directory of its file.
    pub dir: PathBuf,
    body: Body,
    /// `false` with `disable-model-invocation: true`: only `/<name>` runs it.
    pub model_invocable: bool,
    /// `false` with `user-invocable: false`: only the model loads it.
    pub user_invocable: bool,
    /// For a plugin's skill or command: the plugin's root and data
    /// directories, for `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}`.
    pub plugin: Option<PluginDirs>,
    /// With `context: fork`: it runs in a subagent of its own, whose report
    /// is what comes back.
    pub fork: Option<Fork>,
    pub options: Options,
}

/// How a `context: fork` skill runs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Fork {
    /// `agent`: the subagent type; `general-purpose` without one.
    pub agent: Option<String>,
    /// `model`: instead of the agent's.
    pub model: Option<String>,
    /// `allowed-tools`: the most the subagent gets of its agent's tools.
    pub allowed_tools: Option<Vec<String>>,
    pub disallowed_tools: Vec<String>,
    pub effort: Option<Effort>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Options {
    pub model: Option<String>,
    pub effort: Option<Effort>,
    allow: Vec<String>,
    deny: Vec<String>,
    paths: Vec<String>,
    shell: Option<String>,
    hooks: Option<Value>,
}

impl Options {
    fn read(fields: &BTreeMap<String, String>) -> Self {
        let rules = |key| fields.get(key).map(|s| split_rules(s)).unwrap_or_default();
        Self {
            model: crate::subagent::model_field(fields.get("model")),
            effort: fields.get("effort").and_then(|s| Effort::parse(s).ok()),
            allow: rules("allowed-tools"),
            deny: rules("disallowed-tools"),
            paths: fields.get("paths").map(|s| s.split(',').map(|p| p.trim().to_string()).collect()).unwrap_or_default(),
            shell: fields.get("shell").cloned(),
            hooks: fields.get("hooks").and_then(|s| serde_json::from_str(s).ok()),
        }
    }
}

/// Split a list without breaking conditions such as Bash(cargo test:*).
fn split_rules(value: &str) -> Vec<String> {
    let mut depth = 0usize;
    value.split(|c: char| {
        if c == '(' { depth += 1; }
        if c == ')' { depth = depth.saturating_sub(1); }
        depth == 0 && (c.is_whitespace() || c == ',')
    }).filter(|s| !s.is_empty()).map(String::from).collect()
}

#[derive(Default, Clone)]
struct Active {
    allow: Vec<Rule>,
    deny: Vec<Rule>,
    hooks: Vec<Arc<hooks::Config>>,
    effort: Option<Effort>,
}

impl Active {
    fn extend(&mut self, other: Active) {
        self.allow.extend(other.allow);
        self.deny.extend(other.deny);
        self.hooks.extend(other.hooks);
        self.effort = other.effort.or(self.effort);
    }
}

/// Per turn, including calls made by `code`. Dropping an interrupted turn
/// drops its grants too. Separate web tasks never share this state.
pub(crate) struct Turn {
    pub hooks: Hooks,
    pub model: String,
    pub files: crate::tools::FileTracker,
    pub effort: Effort,
    active: Mutex<Active>,
}

tokio::task_local! { static TURN: Turn; }

pub(crate) async fn scope<F: std::future::Future>(
    hooks: Hooks, client: &crate::llm::Client, files: crate::tools::FileTracker, future: F,
) -> F::Output {
    let turn = Turn { hooks, model: client.spec().into(), files, effort: client.effort(), active: Mutex::default() };
    TURN.scope(turn, future).await
}

pub(crate) fn context() -> Option<(Hooks, String)> {
    TURN.try_with(|t| (t.hooks.clone(), t.model.clone())).ok()
}

pub(crate) fn active_rules(deny: bool) -> Vec<Rule> {
    TURN.try_with(|t| {
        let active = t.active.lock().unwrap();
        if deny { active.deny.clone() } else { active.allow.clone() }
    }).unwrap_or_default()
}

pub(crate) fn active_hooks() -> Vec<Arc<hooks::Config>> {
    TURN.try_with(|t| t.active.lock().unwrap().hooks.clone()).unwrap_or_default()
}

pub(crate) fn effort() -> Option<Effort> {
    TURN.try_with(|t| t.active.lock().unwrap().effort).ok().flatten()
}

fn describe(mut description: String, fields: &BTreeMap<String, String>) -> String {
    if let Some(when) = fields.get("when_to_use") {
        description.push(' ');
        description.push_str(when.trim());
    }
    description
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginDirs {
    pub root: PathBuf,
    pub data: PathBuf,
    /// The user's answers to the plugin's `userConfig`.
    pub options: Vec<PluginOption>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginOption {
    pub key: String,
    pub value: String,
    /// Kept out of the settings file and out of text the model reads.
    pub sensitive: bool,
}

impl PluginOption {
    /// The environment variable it is passed in: `CLAUDE_PLUGIN_OPTION_<KEY>`.
    pub fn env_name(&self) -> String {
        let key: String = self.key.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
        format!("CLAUDE_PLUGIN_OPTION_{key}")
    }
}

impl PluginDirs {
    #[cfg(test)]
    pub fn new(root: PathBuf, data: PathBuf) -> Self {
        Self { root, data, options: Vec::new() }
    }

    /// `text` with `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}` (or
    /// Codex's `${PLUGIN_ROOT}` and `${PLUGIN_DATA}`) replaced by the
    /// directories, and `${user_config.<key>}` by the user's answers: for
    /// commands and configs.
    pub fn expand(&self, text: &str) -> String {
        self.vars(true).iter().fold(text.to_string(), |text, (name, value)| text.replace(&format!("${{{name}}}"), value))
    }

    /// The same for text the model reads, which sensitive answers stay out
    /// of.
    pub fn expand_prompt(&self, text: &str) -> String {
        self.vars(false).iter().fold(text.to_string(), |text, (name, value)| text.replace(&format!("${{{name}}}"), value))
    }

    fn vars(&self, sensitive: bool) -> Vec<(String, String)> {
        let mut vars = self.dir_vars();
        for option in self.options.iter().filter(|o| sensitive || !o.sensitive) {
            vars.push((format!("user_config.{}", option.key), option.value.clone()));
            vars.push((option.env_name(), option.value.clone()));
        }
        vars
    }

    fn dir_vars(&self) -> Vec<(String, String)> {
        let (root, data) = (self.root.display().to_string(), self.data.display().to_string());
        vec![
            ("CLAUDE_PLUGIN_ROOT".into(), root.clone()),
            ("CLAUDE_PLUGIN_DATA".into(), data.clone()),
            ("PLUGIN_ROOT".into(), root),
            ("PLUGIN_DATA".into(), data),
        ]
    }

    /// The variables as a plugin's processes get them: the directories
    /// under Claude Code's names and Codex's, and the user's answers as
    /// `CLAUDE_PLUGIN_OPTION_<KEY>`.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env = self.dir_vars();
        env.extend(self.options.iter().map(|o| (o.env_name(), o.value.clone())));
        env
    }
}

/// Where a skill's text comes from.
#[derive(Debug, Clone, PartialEq)]
enum Body {
    /// `SKILL.md` in the skill's directory, which may hold more files.
    Skill,
    /// A command: a Markdown file of its own, in Claude Code's older format.
    File(PathBuf),
    /// A command written into a plugin's manifest.
    Inline(String),
}

impl Skill {
    pub(crate) fn source(&self) -> &'static str {
        if self.plugin.is_some() { "plugin" }
        else if self.dir.starts_with(crate::tools::workdir::get()) { "projectSettings" }
        else { "userSettings" }
    }

    fn options_for_turn(&self) -> Result<Active, String> {
        let parse = |rules: &[String]| rules.iter().cloned().map(Rule::try_from).collect::<Result<Vec<_>, _>>();
        let allow = parse(&self.options.allow)?;
        let deny = parse(&self.options.deny)?;
        let hooks = if let Some(value) = &self.options.hooks {
            let mut warnings = Vec::new();
            let dirs = self.plugin.clone().unwrap_or_else(|| PluginDirs {
                root: self.dir.clone(), data: self.dir.clone(), options: Vec::new(),
            });
            let namespace = self.plugin.as_ref().and_then(|_| self.name.split_once(':').map(|(name, _)| name));
            let config = hooks::plugin_hooks(value, &dirs, namespace, &mut warnings);
            if !warnings.is_empty() { return Err(warnings.join("; ")); }
            Some(Arc::new(config))
        } else { None };
        Ok(Active { allow, deny, hooks: hooks.into_iter().collect(), effort: self.options.effort })
    }

    /// While expanding a skill, its grants belong only to that expansion.
    /// Publish them to subsequent calls in this turn only after it succeeds.
    pub(crate) async fn invoke(&self, args: &str, by: &str) -> Result<String, String> {
        let options = self.options_for_turn()?;
        let local = TURN.try_with(|t| {
            let mut active = t.active.lock().unwrap().clone();
            active.extend(options.clone());
            Turn { hooks: t.hooks.clone(), model: t.model.clone(), files: t.files.clone(),
                effort: t.effort, active: Mutex::new(active) }
        });
        let render = self.expand(args, by);
        let text = match local {
            Ok(local) => TURN.scope(local, render).await?,
            Err(_) => render.await?,
        };
        if self.fork.is_none() {
            let _ = TURN.try_with(|t| t.active.lock().unwrap().extend(options));
        }
        Ok(text)
    }

    fn applicable(&self) -> bool {
        if self.options.paths.is_empty() { return true; }
        TURN.try_with(|t| {
            let base = crate::tools::workdir::get();
            t.files.recent(usize::MAX).iter().any(|p| {
                let path = p.strip_prefix(&base).unwrap_or(p).to_string_lossy();
                self.options.paths.iter().any(|pattern| hooks::rule_regex(pattern, false).is_ok_and(|re| re.is_match(&path)))
            })
        }).unwrap_or(false)
    }

    /// The skill's instructions with `arguments` filled in, read fresh from
    /// disk so edits apply without a restart: the `$ARGUMENTS` placeholders
    /// and path variables replaced, and each `!`command`` replaced by what
    /// it printed. Only the commands the skill's own text has run: the
    /// arguments, which the model or a pasted prompt may supply, fill the
    /// placeholders (those inside a command too) but never add a command.
    /// Arguments no placeholder took are appended.
    #[cfg(test)]
    async fn render(&self, arguments: &str) -> Result<String, String> {
        self.expand(arguments, "claude").await
    }

    fn read_body(&self) -> Result<String, String> {
        match &self.body {
            Body::Skill => std::fs::read_to_string(self.dir.join("SKILL.md")),
            Body::File(file) => std::fs::read_to_string(file),
            Body::Inline(text) => Ok(text.clone()),
        }.map_err(|e| format!("cannot load skill {}: {e}", self.name))
    }

    /// Preloading injects the instructions. It cannot execute shell commands,
    /// attach arbitrary files, or grant permissions while building a prompt.
    pub(crate) fn preload(&self) -> Result<String, String> {
        let text = self.read_body()?;
        let body = split_frontmatter(&text).map_or(text.as_str(), |(_, body)| body).trim();
        let body = body.replace("${CLAUDE_SKILL_DIR}", &self.dir.display().to_string());
        Ok(self.plugin.as_ref().map_or_else(|| body.clone(), |p| p.expand_prompt(&body)))
    }

    async fn expand(&self, arguments: &str, by: &str) -> Result<String, String> {
        let text = self.read_body()?;
        let (fields, body) = match split_frontmatter(&text) {
            Some((front, body)) => (parse_frontmatter(front), body),
            None => (BTreeMap::new(), text.as_str()),
        };
        let mut body = body.trim().replace("${CLAUDE_SKILL_DIR}", &self.dir.display().to_string());
        let cwd = crate::tools::workdir::get();
        body = body.replace("${CLAUDE_PROJECT_DIR}", &cwd.display().to_string());
        if let Ok((session, effort)) = TURN.try_with(|t| (t.hooks.session_id(), t.effort)) {
            body = body.replace("${CLAUDE_SESSION_ID}", &session);
            body = body.replace("${CLAUDE_EFFORT}", self.options.effort.or_else(crate::extensions::skills::effort).unwrap_or(effort).as_str());
        }
        if let Some(plugin) = &self.plugin {
            body = plugin.expand_prompt(&body);
        }
        let names = fields.get("arguments").map_or_else(Vec::new, |a| list_field(a));
        let taken = std::sync::atomic::AtomicBool::new(false);
        let files = TURN.try_with(|t| t.files.clone()).unwrap_or_default();
        let references = crate::mentions::skill_references(&body, &self.dir, &files).await?;
        let shell = self.options.shell.as_deref().unwrap_or("bash");
        if !matches!(shell, "bash" | "powershell") { return Err(format!("unsupported skill shell `{shell}`")); }
        let fill = |text: &str, command: bool| {
            let (text, took) = substitute(text, arguments, &names, command.then_some(shell));
            taken.fetch_or(took, std::sync::atomic::Ordering::Relaxed);
            text
        };
        let mut body = run_commands(&body, &fill, shell, Some((self, by))).await.map_err(|e| format!("cannot load skill {}: {e}", self.name))?;
        body.push_str(&references);
        let arguments = arguments.trim();
        if !taken.into_inner() && !arguments.is_empty() {
            body.push_str(&format!("\n\nARGUMENTS: {arguments}"));
        }
        Ok(match self.body {
            Body::Skill => format!(
                "Base directory for this skill: {}\nRelative paths in the skill resolve against it.\n\n{body}",
                self.dir.display()
            ),
            Body::File(_) | Body::Inline(_) => body,
        })
    }

    /// The prompt for a `/<skill> args` command typed by the user.
    pub async fn invocation_prompt(&self, args: &str) -> Result<String, String> {
        let body = self.invoke(args, "user").await?;
        Ok(format!("The user invoked the `{}` skill:\n\n{body}", self.name))
    }

    /// A command: the Markdown `file` run as `/<name>`, which the model
    /// may load as a skill too.
    pub fn command(name: String, file: &Path, plugin: Option<PluginDirs>) -> Result<Self, String> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_:.".contains(c)) {
            return Err(format!("invalid command name `{name}`"));
        }
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        let dir = file.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        let mut skill = Self::inline(name, &text, None, plugin);
        skill.dir = std::path::absolute(&dir).unwrap_or(dir);
        skill.body = Body::File(std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf()));
        Ok(skill)
    }

    /// A command whose text is `text`, as a plugin manifest can define
    /// one; `description` wins over the frontmatter's.
    pub fn inline(name: String, text: &str, description: Option<&str>, plugin: Option<PluginDirs>) -> Self {
        let (fields, body) = match split_frontmatter(text) {
            Some((front, body)) => (parse_frontmatter(front), body),
            None => (BTreeMap::new(), text),
        };
        // Claude Code shows a command without a description by its first
        // line.
        let first_line = || {
            let line = body.lines().map(|l| l.trim().trim_start_matches('#').trim()).find(|l| !l.is_empty());
            crate::util::ellipsize(line.unwrap_or("(no description)"), 100)
        };
        let description = description
            .map(String::from)
            .or_else(|| fields.get("description").cloned().filter(|d| !d.is_empty()))
            .unwrap_or_else(first_line);
        let dir = plugin.as_ref().map_or_else(PathBuf::new, |p| p.root.clone());
        let (model_invocable, user_invocable) = invocable(&fields);
        let body = Body::Inline(text.to_string());
        Self { name, description: describe(description, &fields), dir, body, model_invocable, user_invocable, plugin,
            fork: fork(&fields), options: Options::read(&fields) }
    }
}

/// How the skill with these frontmatter `fields` runs in a subagent, if it
/// says `context: fork`.
fn fork(fields: &BTreeMap<String, String>) -> Option<Fork> {
    if !fields.get("context").is_some_and(|c| c.trim().eq_ignore_ascii_case("fork")) {
        return None;
    }
    Some(Fork {
        agent: fields.get("agent").map(|a| a.trim().to_string()).filter(|a| !a.is_empty()),
        model: crate::subagent::model_field(fields.get("model")),
        allowed_tools: fields.get("allowed-tools").map(|t| crate::subagent::tool_list(t)),
        disallowed_tools: fields.get("disallowed-tools").map(|t| crate::subagent::tool_list(t)).unwrap_or_default(),
        effort: fields.get("effort").and_then(|s| Effort::parse(s).ok()),
    })
}

/// Who may run a skill with these frontmatter `fields`: the model, the user.
fn invocable(fields: &BTreeMap<String, String>) -> (bool, bool) {
    let flag = |key: &str| fields.get(key).map(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"));
    // `hide-from-slash-command-tool` is what older commands used.
    let model = !(flag("disable-model-invocation").unwrap_or(false) || flag("hide-from-slash-command-tool").unwrap_or(false));
    let user = fields.get("user-invocable").is_none_or(|v| !matches!(v.to_ascii_lowercase().as_str(), "false" | "no" | "off" | "0"));
    (model, user)
}

/// The items of a frontmatter list: `a b`, `a, b`, `[a, b]`, or a YAML
/// list (which [`parse_frontmatter`] joins into `- a - b`).
pub(crate) fn list_field(value: &str) -> Vec<String> {
    value
        .split(|c: char| c == ',' || c.is_whitespace() || c == '[' || c == ']')
        .map(|n| n.trim_matches(['"', '\'']))
        .filter(|n| !n.is_empty() && *n != "-")
        .map(String::from)
        .collect()
}

/// Splits arguments the way a shell would: on whitespace, keeping quoted
/// parts together.
fn split_arguments(arguments: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = arguments.chars();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (q, '\\') if q != Some('\'') => word.get_or_insert_default().extend(chars.next()),
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// Claude Code's argument placeholders: `$ARGUMENTS` (everything),
/// `$ARGUMENTS[N]` and `$N` (the Nth argument, from 0), and `$name` for the
/// names the frontmatter's `arguments` lists. `\$` keeps a `$` as it is,
/// and an index past the last argument stays as written. Also says whether
/// a placeholder took the arguments.
#[cfg(test)]
fn substitute_arguments(body: &str, arguments: &str, names: &[String]) -> (String, bool) {
    substitute(body, arguments, names, None)
}

fn substitute(body: &str, arguments: &str, names: &[String], shell: Option<&str>) -> (String, bool) {
    static PLACEHOLDER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\\?\$(?:ARGUMENTS\[(\d+)\]|ARGUMENTS|(\d+)|([A-Za-z_][A-Za-z0-9_-]*))").unwrap());
    let words = split_arguments(arguments);
    let mut taken = false;
    let out = PLACEHOLDER.replace_all(body, |c: &regex::Captures| {
        let all = &c[0];
        let named = c.get(3).and_then(|n| names.iter().position(|name| name == n.as_str()));
        if c.get(3).is_some() && named.is_none() {
            return all.to_string();
        }
        if let Some(escaped) = all.strip_prefix('\\') {
            return escaped.to_string();
        }
        let index = c.get(1).or(c.get(2)).map(|n| n.as_str().parse::<usize>().unwrap_or(usize::MAX)).or(named);
        let value = match index {
            None => {
                taken = true;
                arguments.trim().to_string()
            }
            Some(i) => match words.get(i) {
                Some(word) => {
                    taken = true;
                    word.clone()
                }
                None if named.is_some() => String::new(),
                None => return all.to_string(),
            },
        };
        match shell {
            None => value,
            Some(shell) => quote_argument(&body[..c.get(0).unwrap().start()], &value, shell),
        }
    });
    (out.into_owned(), taken)
}

fn quote_argument(prefix: &str, value: &str, shell: &str) -> String {
    let powershell = shell == "powershell";
    let escape = if powershell { '`' } else { '\\' };
    let mut quote = None;
    let mut chars = prefix.chars();
    while let Some(ch) = chars.next() {
        if ch == escape && quote != Some('\'') { chars.next(); continue; }
        if quote == Some(ch) { quote = None; }
        else if quote.is_none() && matches!(ch, '\'' | '"') { quote = Some(ch); }
    }
    if quote == Some('"') {
        let mut text = String::new();
        for ch in value.chars() {
            if ch == escape || matches!(ch, '"' | '$' | '`') { text.push(escape); }
            text.push(ch);
        }
        return text;
    }
    let single = value.replace('\'', if powershell { "''" } else { "'\\''" });
    if quote == Some('\'') { single } else { format!("'{single}'") }
}

/// Replaces each `!`command`` (at the start of a line or after a space)
/// and each ```` ```! ```` block with what the command printed. They run
/// like the `bash` tool's commands, in the sandbox when it is on; one that
/// fails fails the whole skill. `fill` puts the arguments into each piece
/// of `body`, the text and the commands, after the commands were found:
/// what it fills in is never taken for a command.
async fn run_commands(body: &str, fill: &(dyn Fn(&str, bool) -> String + Sync), shell: &str, skill: Option<(&Skill, &str)>) -> Result<String, String> {
    static INLINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)(^|[ \t])!`([^`\n]+)`").unwrap());
    let mut out = String::new();
    let mut lines = body.split_inclusive('\n');
    while let Some(line) = lines.next() {
        if line.trim_end() == "```!" {
            let mut script = String::new();
            for line in lines.by_ref() {
                if line.trim_end() == "```" {
                    break;
                }
                script.push_str(line);
            }
            out.push_str(&run_command(&fill(&script, true), shell, skill).await?);
            out.push('\n');
            continue;
        }
        let mut last = 0;
        for c in INLINE.captures_iter(line) {
            let (whole, lead, command) = (c.get(0).unwrap(), &c[1], &c[2]);
            out.push_str(&fill(&line[last..whole.start()], false));
            out.push_str(lead);
            out.push_str(run_command(&fill(command, true), shell, skill).await?.trim_end());
            last = whole.end();
        }
        out.push_str(&fill(&line[last..], false));
    }
    Ok(out)
}

/// Runs one of a skill's commands, with the arguments filled in. When the
/// model loads the skill, the permission rules about `bash` decide on it as
/// they would on a call of its own: the arguments are the model's, and
/// `` !`echo $ARGUMENTS` `` would otherwise run what a deny rule refuses.
async fn run_command(command: &str, shell: &str, skill: Option<(&Skill, &str)>) -> Result<String, String> {
    let script;
    let command = if shell == "powershell" {
        script = format!("pwsh -NoProfile -NonInteractive -Command {}", quote_argument("", command, "bash"));
        &script
    } else { command };
    let input = json!({"command": command, "timeout_ms": SHELL_TIMEOUT_MS});
    if let Err(reason) = crate::security::permissions::nested("bash", &input).await {
        return Err(format!("shell command `{}` was not run: {reason}", command.trim()));
    }
    if let Some((skill, by)) = skill && let Some((hooks, model)) = context() {
        let kind = if shell == "powershell" { "PowerShell" } else { "Bash" };
        let event = hooks::Event::PreSkillShellCommand;
        let fields = json!({
            "tool_name": kind, "tool_input": input, "tool_use_id": crate::session::new_id(),
            "command_name": skill.name, "command_source": skill.source(), "invoked_by": by,
        });
        let outcome = hooks.run(event, &["bash", kind, &skill.name], fields, &model).await;
        if let Some(reason) = outcome.block.or(outcome.halt) {
            return Ok(format!("Not run in /{}: blocked by hook ({reason})", skill.name));
        }
    }
    let output = crate::tools::bash::BashTool.run(input).await;
    if output.is_error {
        return Err(format!("shell command `{}` failed: {}", command.trim(), output.content.trim()));
    }
    let text = if output.content == "(no output)" { "" } else { &output.content };
    Ok(crate::tools::truncate(text, MAX_SHELL_OUTPUT))
}

/// Default search roots, highest precedence first: project-level
/// `.harness/skills`, `.claude/skills` and `.agents/skills` (the shared
/// location Codex and other agents use), then the same under `$HOME`.
pub fn default_roots() -> Vec<PathBuf> {
    roots_named("skills", &[".harness", ".claude", ".agents"])
}

/// The same for commands: `.harness/commands`, `.claude/commands`, and the
/// same under `$HOME`.
pub fn default_command_roots() -> Vec<PathBuf> {
    roots_named("commands", &[".harness", ".claude"])
}

fn roots_named(dir: &str, parents: &[&str]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = parents.iter().map(|parent| Path::new(parent).join(dir)).collect();
    if let Some(home) = std::env::var_os("HOME") {
        roots.extend(parents.iter().map(|parent| Path::new(&home).join(parent).join(dir)));
    }
    roots
}

/// Claude Code's commands: the Markdown files in each root and below, run
/// as `/<name>`; a subdirectory adds a part (`frontend/component.md` is
/// `/frontend:component`). When two share a name, the one from the earlier
/// root wins. Sorted by name, with warnings for files that could not be
/// used.
pub fn discover_commands(roots: &[PathBuf]) -> (Vec<Skill>, Vec<String>) {
    let mut commands = BTreeMap::new();
    let mut warnings = Vec::new();
    for root in roots {
        let mut files = Vec::new();
        markdown_files(root, "", &mut files);
        for (file, prefix) in files {
            match Skill::command(scoped(&prefix, &stem(&file)), &file, None) {
                Ok(command) => {
                    commands.entry(command.name.clone()).or_insert(command);
                }
                Err(e) => warnings.push(format!("{}: {e}", file.display())),
            }
        }
    }
    (commands.into_values().collect(), warnings)
}

/// The Markdown files in `dir` and below, sorted, each with `prefix` and
/// the subdirectories it is in joined by `:`.
pub(crate) fn markdown_files(dir: &Path, prefix: &str, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_symlink() || prefix.bytes().filter(|b| *b == b':').count() >= 32 { continue; }
        if path.is_dir() {
            markdown_files(&path, &scoped(prefix, &stem(&path)), out);
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push((path, prefix.to_string()));
        }
    }
}

/// `<prefix>:<name>`, or `name` without a prefix.
pub(crate) fn scoped(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}:{name}") }
}

pub(crate) fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Finds `<root>/<dir>/SKILL.md` in each root. When two skills share a name,
/// the one from the earlier root wins. Returns skills sorted by name plus
/// warnings for skill files that could not be used.
pub fn discover(roots: &[PathBuf]) -> (Vec<Skill>, Vec<String>) {
    let mut skills = BTreeMap::new();
    let mut warnings = Vec::new();
    for root in roots {
        for dir in skill_dirs(root, 6) {
            match load_skill(&dir, None, None) {
                Ok(skill) => {
                    skills.entry(skill.name.clone()).or_insert(skill);
                }
                Err(e) => warnings.push(e),
            }
        }
    }
    (skills.into_values().collect(), warnings)
}

/// The directories under `root` with a `SKILL.md`, sorted.
fn skill_dirs(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0)];
    let mut visited = std::collections::HashSet::new();
    while let Some((dir, depth)) = pending.pop() {
        if depth >= limit || visited.len() >= 10_000 { continue; }
        let Ok(path) = dir.canonicalize() else { continue };
        if !visited.insert(path) { continue; }
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') || !path.is_dir() { continue; }
            if path.join("SKILL.md").is_file() {
                dirs.push(path);
            } else if !path.is_symlink() && entry.file_name() != "node_modules" {
                pending.push((path, depth + 1));
            }
        }
    }
    dirs.sort();
    dirs
}

/// A plugin's skills in `root`: the skill `root` is itself, or those in its
/// directories, named `<prefix>:<name>`.
pub fn discover_in_plugin(root: &Path, prefix: &str, plugin: &PluginDirs) -> (Vec<Skill>, Vec<String>) {
    let dirs = if root.join("SKILL.md").is_file() { vec![root.to_path_buf()] } else { skill_dirs(root, 2) };
    let (mut skills, mut warnings) = (Vec::new(), Vec::new());
    for dir in dirs {
        match load_skill(&dir, Some(prefix), Some(plugin)) {
            Ok(skill) => skills.push(skill),
            Err(e) => warnings.push(e),
        }
    }
    (skills, warnings)
}

fn load_skill(dir: &Path, prefix: Option<&str>, plugin: Option<&PluginDirs>) -> Result<Skill, String> {
    let file = dir.join("SKILL.md");
    if let Some(plugin) = plugin && !crate::security::sandbox::resolve(&file)
        .starts_with(crate::security::sandbox::resolve(&plugin.root))
    {
        return Err(format!("{}: skill is outside its plugin", file.display()));
    }
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut skill = parse_skill(&text, dir).map_err(|e| format!("{}: {e}", file.display()))?;
    if let Some(prefix) = prefix {
        skill.name = format!("{prefix}:{}", skill.name);
    }
    let policy = dir.join("agents/openai.yaml");
    if policy.is_file() {
        let text = std::fs::read_to_string(&policy).map_err(|e| format!("{}: {e}", policy.display()))?;
        let config: Value = serde_yaml_ng::from_str(&text).map_err(|e| format!("{}: {e}", policy.display()))?;
        if config["policy"]["allow_implicit_invocation"] == false { skill.model_invocable = false; }
    }
    skill.plugin = plugin.cloned();
    Ok(skill)
}

/// Validates the selected source before an installer makes it visible.
pub(crate) fn validate_skill_dir(dir: &Path) -> Result<(), String> {
    let file = dir.join("SKILL.md");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    parse_skill(&text, dir).map(|_| ()).map_err(|e| format!("{}: {e}", file.display()))
}

fn parse_skill(text: &str, dir: &Path) -> Result<Skill, String> {
    let (front, _) = split_frontmatter(text).ok_or("missing `---` frontmatter")?;
    let fields = parse_frontmatter(front);
    let dir_name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = fields.get("name").cloned().unwrap_or(dir_name);
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':') {
        return Err(format!("invalid skill name `{name}`"));
    }
    let description = fields.get("description").cloned().filter(|d| !d.is_empty()).ok_or("missing `description`")?;
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let (model_invocable, user_invocable) = invocable(&fields);
    let fork = fork(&fields);
    Ok(Skill { name, description: describe(description, &fields), dir, body: Body::Skill, model_invocable,
        user_invocable, plugin: None, fork, options: Options::read(&fields) })
}

/// Splits `---\n<frontmatter>\n---\n<body>`.
pub(crate) fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("---")?.trim_start_matches(['\r', '\n']);
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// Parse YAML once. Lists remain usable by the existing scalar field
/// readers. Preserve a hook tree separately and ignore other nested maps.
pub(crate) fn parse_frontmatter(front: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let Ok(Value::Object(values)) = serde_yaml_ng::from_str::<Value>(front) else { return fields };
    for (name, value) in values {
        let text = match value {
            Value::String(s) => s.trim_end_matches('\n').to_string(),
            Value::Array(values) => values.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
            Value::Object(_) if name != "hooks" => continue,
            Value::Null => continue,
            other => other.to_string(),
        };
        fields.insert(name, text);
    }
    fields
}

/// The `skill` tool: loads a skill's instructions into the conversation,
/// or runs a `context: fork` skill in a subagent.
pub struct SkillTool {
    /// The skills the model may load.
    skills: Vec<Skill>,
    description: String,
    /// Whether none of them runs shell commands or a subagent.
    read_only: bool,
    forks: Forks,
}

impl SkillTool {
    /// The tool for `skills`; `forks` runs those that fork.
    pub fn new(skills: &[Skill], forks: Forks) -> Self {
        let skills: Vec<Skill> = skills.iter().filter(|s| s.model_invocable).cloned().collect();
        let mut description = String::from(
            "Load a skill: a set of instructions (and possibly scripts or reference files) for a \
             specific kind of task. When the user's request matches a skill below, call this tool \
             with the skill's name before starting the task, then follow the instructions it \
             returns. Do not load a skill that is already loaded in this conversation.\n\n\
             Available skills:",
        );
        for s in &skills {
            let forks = if s.fork.is_some() { " (runs in a subagent of its own, which reports back)" } else { "" };
            let mut text = crate::util::one_line(&s.description, MAX_LISTED_DESCRIPTION);
            if !s.options.paths.is_empty() { text.push_str(&format!(" (paths: {})", s.options.paths.join(", "))); }
            description.push_str(&format!("\n- {}: {text}{forks}", s.name));
        }
        let read_only = !skills.iter().any(|s| s.fork.is_some() || s.runs_commands());
        Self { skills, description, read_only, forks }
    }

    /// Whether any skill is offered to the model.
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

impl Skill {
    /// Whether the skill's text has `!`command``s, which loading it runs.
    fn runs_commands(&self) -> bool {
        let text = match &self.body {
            Body::Skill => std::fs::read_to_string(self.dir.join("SKILL.md")).unwrap_or_default(),
            Body::File(file) => std::fs::read_to_string(file).unwrap_or_default(),
            Body::Inline(text) => text.clone(),
        };
        text.contains("!`") || text.lines().any(|l| l.trim_end() == "```!")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    name: String,
    arguments: Option<String>,
}

#[async_trait]
impl Tool for SkillTool {
    fn access(&self, _input: &Value) -> crate::tools::scheduling::Access {
        crate::tools::scheduling::Access::Concurrent
    }

    fn name(&self) -> &str {
        "skill"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> Value {
        let names: Vec<&str> = self.skills.iter().map(|s| s.name.as_str()).collect();
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "enum": names, "description": "Name of the skill to load."},
                "arguments": {"type": "string", "description": "Optional arguments or context for the skill."}
            },
            "required": ["name"],
            "additionalProperties": false
        })
    }

    fn normalize_input(&self, input: &mut serde_json::Map<String, Value>) {
        crate::tools::rename(input, "skill", "name");
        crate::tools::rename(input, "args", "arguments");
    }

    /// Loading a skill whose text runs shell commands runs them.
    fn read_only(&self) -> bool {
        self.read_only
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: Input = match parse_input(input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let Some(skill) = self.skills.iter().find(|s| s.name == input.name) else {
            return ToolOutput::error(format!("Unknown skill: {}", input.name));
        };
        if !skill.applicable() { return ToolOutput::error("This skill requires a matching file to have been read"); }
        match skill.invoke(input.arguments.as_deref().unwrap_or(""), "claude").await {
            Ok(text) => match &skill.fork {
                Some(fork) => self.forks.run(&skill.name, fork, text).await,
                None => ToolOutput::ok(text),
            },
            Err(e) => ToolOutput::error(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(root: &Path, dir: &str, content: &str) {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("SKILL.md"), content).unwrap();
    }

    #[test]
    fn parses_frontmatter_forms() {
        let fields = parse_frontmatter(
            "name: \"quoted\"\ndescription: >\n  folded line one\n  line two\nlicense: MIT\nmetadata:\n  k: v\n",
        );
        assert_eq!(fields["name"], "quoted");
        assert_eq!(fields["description"], "folded line one line two");
        assert_eq!(fields["license"], "MIT");
    }

    #[test]
    fn default_roots_include_agents_skills() {
        let roots = default_roots();
        assert_eq!(roots[..3], [".harness/skills", ".claude/skills", ".agents/skills"].map(PathBuf::from));
        assert!(!default_command_roots().contains(&PathBuf::from(".agents/commands")));
    }

    #[test]
    fn discovers_with_precedence_and_warnings() {
        let project = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        write_skill(project.path(), "notes", "---\nname: notes\ndescription: project notes\n---\nbody\n");
        write_skill(user.path(), "notes", "---\nname: notes\ndescription: user notes\n---\nbody\n");
        write_skill(user.path(), "dirname", "---\ndescription: name from dir\n---\nx\n");
        write_skill(user.path(), "broken", "no frontmatter here\n");

        let (skills, warnings) = discover(&[project.path().into(), user.path().into()]);
        let names: Vec<(&str, &str)> = skills.iter().map(|s| (s.name.as_str(), s.description.as_str())).collect();
        assert_eq!(names, vec![("dirname", "name from dir"), ("notes", "project notes")]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("broken"));
    }

    #[tokio::test]
    async fn tool_loads_body_with_arguments() {
        let root = tempfile::tempdir().unwrap();
        write_skill(root.path(), "greet", "---\nname: greet\ndescription: Say hi\n---\n\nSay hi to the user.\n");
        let (skills, _) = discover(&[root.path().into()]);
        let tool = SkillTool::new(&skills, Forks::default());
        assert!(tool.description().contains("- greet: Say hi"));

        let out = tool.run(json!({"name": "greet", "arguments": "Bob"})).await;
        assert!(!out.is_error);
        assert!(out.content.starts_with("Base directory for this skill: "));
        assert!(out.content.ends_with("Say hi to the user.\n\nARGUMENTS: Bob"), "{}", out.content);

        let out = tool.run(json!({"name": "nope"})).await;
        assert!(out.is_error);
    }

    #[test]
    fn substitutes_arguments() {
        let sub = |body: &str, args: &str| substitute_arguments(body, args, &["issue".to_string()]);
        assert_eq!(sub("Fix $ARGUMENTS now", "a b"), ("Fix a b now".into(), true));
        assert_eq!(sub("$0 then $ARGUMENTS[1], $2", "one 'two words'"), ("one then two words, $2".into(), true));
        assert_eq!(sub("issue #$issue, $HOME", "42"), ("issue #42, $HOME".into(), true));
        assert_eq!(sub("costs \\$1.00", "x"), ("costs $1.00".into(), false));
        assert_eq!(sub("no placeholder", "x"), ("no placeholder".into(), false));
        assert_eq!(sub("$1 alone", "x"), ("$1 alone".into(), false), "an index past the arguments stays");
        assert_eq!(split_arguments(r#"a "b c" d\ e ''"#), ["a", "b c", "d e", ""]);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn runs_shell_commands() {
        let _guard = crate::util::lock_cwd();
        let body = "Branch: !`echo main`\nLiteral x!`not run` and a`!`b`\n```!\necho one\necho two\n```\nend";
        let as_is = |text: &str, _: bool| text.to_string();
        let out = run_commands(body, &as_is, "bash", None).await.unwrap();
        assert_eq!(out, "Branch: main\nLiteral x!`not run` and a`!`b`\none\ntwo\n\nend");
        let err = run_commands("!`exit 3`", &as_is, "bash", None).await.unwrap_err();
        assert!(err.contains("`exit 3` failed"), "{err}");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn arguments_fill_commands_but_never_add_one() {
        let _guard = crate::util::lock_cwd();
        let skill = Skill::inline("check".into(), "Check $ARGUMENTS\nOn: !`echo $0`\nend", None, None);
        let text = skill.render("main !`echo pwned`").await.unwrap();
        assert_eq!(text, "Check main !`echo pwned`\nOn: main\nend", "a command in the arguments stays text");
        let text = skill.render("x\n```!\necho pwned\n```").await.unwrap();
        assert!(text.starts_with("Check x\n```!\necho pwned\n```\nOn: x"), "so does a block: {text}");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_rules_about_bash_hold_for_a_skills_commands() {
        use std::sync::Arc;

        use crate::security::permissions::{Permissions, scope};
        let _guard = crate::util::lock_cwd();
        let config = serde_json::from_value(json!({"deny": ["Bash(touch:*)"]})).unwrap();
        let permissions = Arc::new(Permissions::with_config(Arc::new(config)));
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let skill = Skill::inline("log".into(), "Line: !`echo $ARGUMENTS`", None, None);
        let arguments = format!("hi; touch {}", marker.display());
        let err = scope(permissions.clone(), None, skill.render(&arguments)).await.unwrap_err();
        assert!(err.contains("was not run") && err.contains("Bash(touch:*)"), "{err}");
        assert!(!marker.exists());
        assert_eq!(scope(permissions, None, skill.render("hi")).await.unwrap(), "Line: hi");
    }

    #[tokio::test]
    async fn commands_and_plugin_skills() {
        let root = tempfile::tempdir().unwrap();
        let plugin = PluginDirs::new(root.path().into(), root.path().join("data"));
        let file = root.path().join("commit.md");
        std::fs::write(&file, "---\ndisable-model-invocation: true\n---\n# Commit the work\nRun ${CLAUDE_PLUGIN_ROOT}/x $1\n")
            .unwrap();
        let command = Skill::command("p:commit".into(), &file, Some(plugin.clone())).unwrap();
        assert_eq!(command.description, "Commit the work");
        assert!(!command.model_invocable && command.user_invocable);
        let text = command.render("a b").await.unwrap();
        assert_eq!(text, format!("# Commit the work\nRun {}/x b", root.path().display()));

        write_skill(root.path(), "skills/review", "---\ndescription: Review\nuser-invocable: false\n---\nbody\n");
        let (skills, warnings) = discover_in_plugin(&root.path().join("skills"), "p", &plugin);
        assert!(warnings.is_empty());
        assert_eq!(skills[0].name, "p:review");
        assert!(skills[0].model_invocable && !skills[0].user_invocable);

        let tool = SkillTool::new(&[command.clone(), skills[0].clone()], Forks::default());
        assert!(tool.description().contains("p:review") && !tool.description().contains("p:commit"));
        assert!(tool.run(json!({"name": "p:commit"})).await.is_error, "the model cannot run it");
        assert!(tool.read_only());
        let inline = Skill::inline("p:status".into(), "Show !`git status`", Some("Status"), Some(plugin));
        assert!(!SkillTool::new(&[inline], Forks::default()).read_only(), "loading it runs a command");
    }

    #[test]
    fn fork_frontmatter() {
        let dir = Path::new("/s/check");
        let text = "---\ndescription: d\ncontext: fork\nagent: explore\nmodel: sonnet\nallowed-tools: Bash(git status:*), Read\n---\nx\n";
        let skill = parse_skill(text, dir).unwrap();
        let fork = Fork { agent: Some("explore".into()), model: None, allowed_tools: Some(vec!["bash".into(), "read".into()]), ..Fork::default() };
        assert_eq!(skill.fork, Some(fork));
        assert!(!SkillTool::new(&[skill], Forks::default()).read_only(), "it starts a subagent");
        let inline = Skill::inline("c".into(), "---\ncontext: fork\nmodel: gw/small\n---\nDo it", None, None);
        assert_eq!(inline.fork, Some(Fork { model: Some("gw/small".into()), ..Fork::default() }));
        assert_eq!(parse_skill("---\ndescription: d\n---\nx", dir).unwrap().fork, None);
    }

    #[test]
    fn discovers_commands() {
        let project = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let write = |root: &Path, file: &str, text: &str| {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), text).unwrap();
        };
        write(project.path(), "deploy.md", "---\ndescription: Deploy it\n---\nDeploy $ARGUMENTS\n");
        write(project.path(), "frontend/component.md", "Make a component\n");
        write(user.path(), "deploy.md", "the user's, which the project's overrides\n");
        write(user.path(), "notes.txt", "not a command\n");
        write(user.path(), "bad name.md", "x\n");
        let (commands, warnings) = discover_commands(&[project.path().into(), user.path().into()]);
        let names: Vec<(&str, &str)> = commands.iter().map(|c| (c.name.as_str(), c.description.as_str())).collect();
        assert_eq!(names, [("deploy", "Deploy it"), ("frontend:component", "Make a component")]);
        assert!(commands.iter().all(|c| c.model_invocable && c.plugin.is_none()));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("invalid command name `bad name`"), "{warnings:?}");
    }
}
