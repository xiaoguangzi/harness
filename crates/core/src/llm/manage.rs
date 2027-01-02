//! `harness provider …` (and the REPL's `/provider …`): adding gateways and
//! the models listed on them, and choosing the default model, by editing
//! the settings file's `providers` and `model`. The REPL switches to the
//! changed setup at once; otherwise it applies at the next start.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use super::config::{Effort, ModelFilter, Protocol, ProviderConfig, Providers, normalize_base_url};
use crate::extensions::plugins::manage::Ask;
use crate::settings::{self, Settings};

pub const USAGE: &str = "\
Usage: harness provider <command>

Commands:
  list                             The providers, their models and the default model
  add <name> [options]             Add a gateway, or change one; asks for what the options leave out
      --protocol P                 anthropic, openai-responses or openai-chat
      --base-url URL                The gateway root, with or without /v1
      --api-key KEY                The key, or '${VAR}' to read it from the environment ('' for none)
      --model MODEL                List a model on it (repeatable)
  remove <name>                    Remove a gateway and its models
  enable <name>                    Use a disabled gateway again
  disable <name>                   Keep a gateway in the settings but stop using its models
  model add <provider>/<model> [--context-window N] [--max-tokens N] [--effort LEVEL] [--default]
                                   List a model (/model offers it), with its own settings
  model remove <provider>/<model>  Take it off the list
  sync <name> [--include PATTERN] [--exclude PATTERN]
                                   List the models the gateway's /v1/models gives, each keeping its
                                   settings; the patterns (* and ?, repeatable) are kept for later syncs
  default <provider>/<model>       Make it the default model

Changes apply at the next start; /provider … in the REPL switches to them at once.
";

/// Whether `args` change the settings (rather than list them).
pub fn changes(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some("add" | "remove" | "rm" | "enable" | "disable" | "model" | "sync" | "default")
    )
}

/// Runs `harness provider <args>`; returns what to print.
pub fn run(args: &[String], ask: &mut dyn Ask) -> Result<Vec<String>> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["help" | "-h" | "--help"] => Ok(USAGE.lines().map(String::from).collect()),
        [] | ["list"] => list(),
        ["add", name, options @ ..] => add(name, options, ask),
        ["remove" | "rm", name] => remove(name),
        ["enable", name] => set_enabled(name, true),
        ["disable", name] => set_enabled(name, false),
        ["model", "add", spec, options @ ..] => add_model(spec, options),
        ["model", "remove" | "rm", spec] => remove_model(spec),
        ["sync", name, options @ ..] => sync(name, options),
        ["default", spec] => set_default(spec),
        _ => bail!(
            "unknown provider command `{}`; see `harness provider help`",
            args.join(" ")
        ),
    }
}

/// Changes the settings with `change`, then adds to its lines why the
/// result cannot be used yet, if it cannot.
fn edit(
    change: impl FnOnce(&mut Map<String, Value>) -> Result<Vec<String>>,
) -> Result<Vec<String>> {
    let mut lines = settings::edit(change)?;
    if let Err(e) = Providers::from_settings(&Settings::load()?) {
        lines.push(format!("not usable yet: {e:#}"));
    }
    Ok(lines)
}

fn list() -> Result<Vec<String>> {
    let settings = Settings::load()?;
    let mut lines = Vec::new();
    let providers = Providers::from_settings(&settings);
    let implicit = providers
        .iter()
        .flat_map(|p| p.names())
        .filter(|n| !settings.providers.contains_key(*n));
    for name in implicit {
        lines.push(format!("{name}  (from the environment)"));
    }
    for (name, p) in &settings.providers {
        let key = match p.api_key.as_deref() {
            Some(k) if k.contains("${") => format!(", key {k}"),
            Some(_) => ", key set".to_string(),
            None => String::new(),
        };
        let state = if p.enabled { "" } else { ", disabled" };
        lines.push(format!(
            "{name}  {} {}{key}{state}",
            p.protocol.as_str(),
            p.base_url
        ));
        for model in p.models.keys() {
            lines.push(format!("  {name}/{model}"));
        }
    }
    match providers {
        Ok(p) => {
            lines.push(format!("default model: {}", p.default_model));
            if let Some(sub) = &p.subagent_model {
                lines.push(format!("subagent model: {sub}"));
            }
        }
        Err(e) => lines.push(format!("not usable yet: {e:#}")),
    }
    Ok(lines)
}

fn set_enabled(name: &str, enabled: bool) -> Result<Vec<String>> {
    edit(|s| {
        let p = settings::object(s, "providers")
            .get_mut(name)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| anyhow!("no provider `{name}` in the settings"))?;
        if enabled {
            p.shift_remove("enabled");
        } else {
            p.insert("enabled".into(), json!(false));
        }
        Ok(vec![format!(
            "{} provider {name}",
            if enabled { "enabled" } else { "disabled" }
        )])
    })
}

/// An omitted credential stays on disk. An empty API key or null header
/// explicitly removes it. No stored secret needs to round-trip through the UI.
#[derive(serde::Deserialize)]
pub struct ProviderEdit {
    pub name: String,
    pub protocol: Protocol,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub auth: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, Option<String>>,
}

impl ProviderEdit {
    /// Patch only connection fields, preserving models and all other overrides.
    pub fn apply(&self, provider: &mut Map<String, Value>) -> Result<()> {
        let old_url = provider.get("base_url").and_then(Value::as_str);
        let base_url = normalize_base_url(self.base_url.as_deref().or(old_url).unwrap_or(""));
        let parse_url = |s: &str| reqwest::Url::parse(&crate::util::expand_env(s)).ok();
        let next = parse_url(&base_url)
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
            .context("请填写有效的 HTTP 或 HTTPS 服务地址")?;
        let moved =
            old_url.is_some_and(|s| parse_url(s).is_none_or(|u| u.origin() != next.origin()));
        if moved && self.api_key.is_none() && provider.contains_key("api_key") {
            bail!("服务地址已跨域，请重新填写或清除原 API 密钥。");
        }
        if let Some(key) = &self.api_key {
            if key.is_empty() {
                provider.shift_remove("api_key");
            } else {
                reqwest::header::HeaderValue::from_str(&crate::util::expand_env(key))
                    .context("API 密钥包含无效字符")?;
                provider.insert("api_key".into(), json!(key));
            }
        }
        if let Some(auth) = &self.auth {
            match auth.as_str() {
                "" => {
                    provider.shift_remove("auth");
                }
                "bearer" | "x-api-key" => {
                    provider.insert("auth".into(), json!(auth));
                }
                _ => bail!("无效的鉴权方式"),
            }
        }
        provider.insert("protocol".into(), json!(self.protocol.as_str()));
        provider.insert("base_url".into(), json!(base_url));

        let headers = settings::object(provider, "headers");
        let mut seen = std::collections::BTreeSet::new();
        for (name, value) in &self.headers {
            let lower = name.to_ascii_lowercase();
            if !seen.insert(lower.clone()) {
                bail!("请求头名称重复，请检查大小写。");
            }
            headers.retain(|k, _| !k.eq_ignore_ascii_case(name));
            if let Some(value) = value {
                reqwest::header::HeaderName::from_bytes(name.as_bytes())
                    .context("请求头名称无效")?;
                if matches!(
                    lower.as_str(),
                    "host"
                        | "content-length"
                        | "content-encoding"
                        | "transfer-encoding"
                        | "connection"
                ) {
                    bail!("该请求头由 HTTP 客户端管理。");
                }
                reqwest::header::HeaderValue::from_str(&crate::util::expand_env(value))
                    .context("请求头的值包含无效字符")?;
                headers.insert(name.clone(), json!(value));
            }
        }
        if moved
            && headers
                .keys()
                .any(|k| !seen.contains(&k.to_ascii_lowercase()))
        {
            bail!("服务地址已跨域，请重新填写或移除原自定义请求头。");
        }
        if headers.is_empty() {
            provider.shift_remove("headers");
        }
        Ok(())
    }
}

fn add(name: &str, args: &[&str], ask: &mut dyn Ask) -> Result<Vec<String>> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        bail!("`{name}`: a provider name is letters, digits, `.`, `_` and `-`");
    }
    let options = options(args, &["protocol", "base-url", "api-key", "model"], &[])?;
    let given = |key: &str| {
        options
            .iter()
            .rev()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    };
    let mut protocol = given("protocol").map(|p| parse_protocol(&p)).transpose()?;
    let mut base_url = given("base-url");
    let mut api_key = given("api-key");
    let mut models: Vec<String> = options
        .iter()
        .filter(|(k, _)| *k == "model")
        .map(|(_, v)| v.to_string())
        .collect();

    let settings = Settings::load()?;
    let existing = settings.providers.get(name);
    // A new provider asks for what the options leave out; an existing
    // one only when there are no options, to change it.
    if existing.is_none() || options.is_empty() {
        if protocol.is_none() {
            let current = existing.map_or(Protocol::Anthropic, |p| p.protocol);
            let answer = ask.ask(
                &format!(
                    "Protocol, anthropic, openai-responses or openai-chat [{}]: ",
                    current.as_str()
                ),
                false,
            );
            protocol = Some(
                answer
                    .filter(|a| !a.trim().is_empty())
                    .map_or(Ok(current), |a| parse_protocol(&a))?,
            );
        }
        if base_url.is_none() {
            let current = existing
                .map(|p| normalize_base_url(&p.base_url))
                .unwrap_or_else(|| default_url(protocol.unwrap()).into());
            let answer = ask.ask(&format!("Base URL [{current}]: "), false);
            base_url = Some(
                answer
                    .map(|a| a.trim().to_string())
                    .filter(|a| !a.is_empty())
                    .unwrap_or(current),
            );
        }
        if api_key.is_none() {
            let keep = if existing.is_some_and(|p| p.api_key.is_some()) {
                "keeps the current one"
            } else {
                "for none"
            };
            let question =
                format!("API key, or ${{VAR}} to read it from the environment (empty {keep}): ");
            let answer = ask.ask(&question, true);
            api_key = answer
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty());
        }
        if models.is_empty() {
            let answer = ask
                .ask("Models to list, separated by spaces (optional): ", false)
                .unwrap_or_default();
            models = answer.split_whitespace().map(String::from).collect();
        }
    }
    // A gateway address pasted with its endpoint path still reaches the API.
    let base_url = base_url.map(|url| normalize_base_url(&url));

    edit(|s| {
        let had_default = Providers::from_settings(&parse(s)?).is_ok();
        let p = settings::object(settings::object(s, "providers"), name);
        let mut changed = Vec::new();
        let protocol = protocol.map(|p| p.as_str().to_string());
        for (key, value) in [
            ("protocol", protocol),
            ("base_url", base_url),
            ("api_key", api_key),
        ] {
            match value {
                // `--api-key ''`: none.
                Some(value) if value.is_empty() => {
                    if p.shift_remove(key).is_some() {
                        changed.push(key);
                    }
                }
                Some(value) => {
                    p.insert(key.into(), value.into());
                    changed.push(key);
                }
                None => {}
            }
        }
        if !models.is_empty() {
            let listed = settings::object(p, "models");
            for model in &models {
                listed.entry(model.as_str()).or_insert_with(|| json!({}));
            }
        }
        let mut lines = vec![match existing {
            None => format!("added provider {name}"),
            Some(_) if changed.is_empty() && models.is_empty() => {
                format!("provider {name} is unchanged")
            }
            Some(_) => format!("changed provider {name}"),
        }];
        if !models.is_empty() {
            lines.push(format!(
                "models: {}",
                models
                    .iter()
                    .map(|m| format!("{name}/{m}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        // The first model becomes the default when there is none to
        // keep, so the setup works straight away.
        if !had_default && let Some(model) = models.first() {
            s.insert("model".into(), format!("{name}/{model}").into());
            lines.push(format!("default model: {name}/{model}"));
        }
        Ok(lines)
    })
}

fn remove(name: &str) -> Result<Vec<String>> {
    edit(|s| {
        let mut lines = vec![format!("removed provider {name}")];
        for key in remove_provider(s, name)? {
            lines.push(format!("`{key}` was one of its models, and is unset now"));
        }
        Ok(lines)
    })
}

/// Remove just this gateway and its qualified model selections in one settings edit.
/// Model IDs may themselves contain slashes or be listed on other gateways.
pub fn remove_provider(s: &mut Map<String, Value>, name: &str) -> Result<Vec<&'static str>> {
    let providers = settings::object(s, "providers");
    if providers.shift_remove(name).is_none() {
        bail!("no provider `{name}` in the settings");
    }
    if providers.is_empty() {
        s.shift_remove("providers");
    }
    let mut unset = Vec::new();
    for key in ["model", "subagent_model", "title_model", "advisor_model"] {
        if s.get(key)
            .and_then(Value::as_str)
            .and_then(|m| m.trim().split_once('/'))
            .is_some_and(|(p, _)| p == name)
        {
            s.shift_remove(key);
            unset.push(key);
        }
    }
    Ok(unset)
}

fn add_model(spec: &str, args: &[&str]) -> Result<Vec<String>> {
    let (provider, model) = split_spec(spec)?;
    let options = options(
        args,
        &["context-window", "max-tokens", "effort"],
        &["default"],
    )?;
    let mut config = Map::new();
    for (key, value) in &options {
        match *key {
            "context-window" | "max-tokens" => {
                let n: u32 = value
                    .parse()
                    .map_err(|_| anyhow!("--{key} takes a number of tokens, not `{value}`"))?;
                config.insert(key.replace('-', "_"), n.into());
            }
            "effort" => {
                config.insert("effort".into(), Effort::parse(value)?.as_str().into());
            }
            _ => {}
        }
    }
    let default = options.iter().any(|(k, _)| *k == "default");
    edit(|s| {
        let models = settings::object(
            settings::object(settings::object(s, "providers"), provider),
            "models",
        );
        let added = !models.contains_key(model);
        settings::object(models, model).extend(config);
        let mut lines = vec![format!(
            "{} {provider}/{model}",
            if added { "listed" } else { "changed" }
        )];
        if default {
            s.insert("model".into(), format!("{provider}/{model}").into());
            lines.push(format!("default model: {provider}/{model}"));
        }
        Ok(lines)
    })
}

fn remove_model(spec: &str) -> Result<Vec<String>> {
    let (provider, model) = split_spec(spec)?;
    edit(|s| {
        let p = settings::object(settings::object(s, "providers"), provider);
        let models = settings::object(p, "models");
        if models.shift_remove(model).is_none() {
            bail!("{provider}/{model} is not listed");
        }
        if models.is_empty() {
            p.shift_remove("models");
        }
        Ok(vec![format!(
            "took {provider}/{model} off the list (it can still be used by name)"
        )])
    })
}

/// Lists on `name` the models its gateway gives that its filter admits
/// (the options' patterns, which replace the saved ones, or those): a
/// listed model keeps its settings, one without a context window gets
/// the gateway's (unless the provider sets one for all), and those it
/// no longer gives go.
fn sync(name: &str, args: &[&str]) -> Result<Vec<String>> {
    let options = options(args, &["include", "exclude"], &[])?;
    let given = |key: &str| {
        options
            .iter()
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
            .collect()
    };
    let settings = Settings::load()?;
    let mut config = settings.providers.get(name).cloned().ok_or_else(|| {
        anyhow!("no provider `{name}` in the settings; add it with `harness provider add {name}`")
    })?;
    let filter = if options.is_empty() {
        config.sync.clone().unwrap_or_default()
    } else {
        ModelFilter {
            include: given("include"),
            exclude: given("exclude"),
        }
    };
    config.expand();
    let offered = list_models(&config)?;
    let offered: Vec<(&str, &Value)> = offered
        .iter()
        .filter_map(|m| {
            m.get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(|id| (id, m))
        })
        .collect();
    let found: BTreeMap<String, Option<u32>> = offered
        .iter()
        .filter(|(id, _)| filter.admits(id))
        .map(|(id, model)| (id.to_string(), context_window(model)))
        .collect();
    let patterns = describe(&filter);
    if found.is_empty() {
        let matching = if patterns.is_empty() {
            String::new()
        } else {
            format!(" matching {patterns}")
        };
        bail!(
            "{} lists no models{matching} ({} in all); nothing changed",
            config.url("models"),
            offered.len()
        );
    }

    edit(|s| {
        let p = settings::object(settings::object(s, "providers"), name);
        let mut changed = false;
        if !options.is_empty() {
            let mut saved = Map::new();
            for (key, patterns) in [("include", &filter.include), ("exclude", &filter.exclude)] {
                if !patterns.is_empty() {
                    saved.insert(key.into(), json!(patterns));
                }
            }
            let saved = (!saved.is_empty()).then_some(Value::Object(saved));
            changed = p.get("sync") != saved.as_ref();
            match saved {
                Some(saved) => p.insert("sync".into(), saved),
                None => p.shift_remove("sync"),
            };
        }
        let old = p
            .get("models")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut models = Map::new();
        for (id, window) in &found {
            let mut entry = old.get(id).cloned().unwrap_or_else(|| json!({}));
            if let (Some(n), Some(e)) = (window, entry.as_object_mut())
                && config.context_window.is_none()
                && !e.contains_key("context_window")
            {
                e.insert("context_window".into(), (*n).into());
            }
            models.insert(id.clone(), entry);
        }
        changed |= old != models;
        p.insert("models".into(), Value::Object(models));

        let spec = |m: &String| format!("{name}/{m}");
        let added: Vec<String> = found
            .keys()
            .filter(|m| !old.contains_key(*m))
            .map(spec)
            .collect();
        let removed: Vec<String> = old
            .keys()
            .filter(|m| !found.contains_key(*m))
            .map(spec)
            .collect();
        let of = format!("{} of the {} models it lists", found.len(), offered.len());
        let by = if patterns.is_empty() {
            String::new()
        } else {
            format!(", by {patterns}")
        };
        let state = if changed {
            "synced provider"
        } else {
            "unchanged provider"
        };
        let mut lines = vec![format!("{state} {name}: {of}{by}")];
        for (what, specs) in [("added", &added), ("removed", &removed)] {
            if !specs.is_empty() {
                lines.push(format!("{what}: {}", specs.join(", ")));
            }
        }
        for key in ["model", "subagent_model", "title_model", "advisor_model"] {
            if let Some(set) = s
                .get(key)
                .and_then(Value::as_str)
                .filter(|m| removed.iter().any(|r| r == m))
            {
                lines.push(format!(
                    "`{key}` is {set}, which the gateway no longer lists"
                ));
            }
        }
        Ok(lines)
    })
}

fn set_default(spec: &str) -> Result<Vec<String>> {
    let mut settings = Settings::load()?;
    settings.model = Some(spec.to_string());
    let resolved = Providers::from_settings(&settings)?.default_model;
    edit(|s| {
        s.insert("model".into(), resolved.clone().into());
        Ok(vec![format!("default model: {resolved}")])
    })
}

/// `<provider>/<model>`, for a provider in the settings.
fn split_spec(spec: &str) -> Result<(&str, &str)> {
    let (provider, model) = spec
        .split_once('/')
        .filter(|(p, m)| !p.is_empty() && !m.is_empty())
        .ok_or_else(|| anyhow!("`{spec}` is not <provider>/<model>"))?;
    if !Settings::load()?.providers.contains_key(provider) {
        bail!(
            "no provider `{provider}` in the settings; add it with `harness provider add {provider}`"
        );
    }
    Ok((provider, model))
}

/// The settings `s` holds.
fn parse(s: &Map<String, Value>) -> Result<Settings> {
    Ok(serde_json::from_value(Value::Object(s.clone()))?)
}

fn parse_protocol(s: &str) -> Result<Protocol> {
    serde_json::from_value(json!(s.trim()))
        .map_err(|_| anyhow!("unknown protocol `{s}` (anthropic, openai-responses or openai-chat)"))
}

fn default_url(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Anthropic => "https://api.anthropic.com",
        Protocol::OpenAiResponses | Protocol::OpenAiChat => "https://api.openai.com/v1",
    }
}

/// The context window an entry of a gateway's model list gives, under one
/// of the names gateways (magpie, OpenRouter, LiteLLM…) give it.
fn context_window(model: &Value) -> Option<u32> {
    let fields = [
        "/context_window",
        "/context_length",
        "/max_input_tokens",
        "/top_provider/context_length",
    ];
    let n = fields
        .iter()
        .find_map(|f| model.pointer(f).and_then(Value::as_u64))?;
    u32::try_from(n).ok().filter(|&n| n > 0)
}

/// `include a, b; exclude c`, or nothing for a filter that takes all.
fn describe(filter: &ModelFilter) -> String {
    let parts = [("include", &filter.include), ("exclude", &filter.exclude)];
    let parts = parts
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(what, p)| format!("{what} {}", p.join(", ")));
    parts.collect::<Vec<_>>().join("; ")
}

/// The entries of the model list the gateway gives at `/v1/models`, page
/// after page where it pages them as the Anthropic API does.
pub fn list_models(config: &ProviderConfig) -> Result<Vec<Value>> {
    // A runtime of its own, as the callers block their thread.
    std::thread::scope(|s| {
        let listing = s.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(fetch_model_pages(config))
        });
        listing
            .join()
            .unwrap_or_else(|_| Err(anyhow!("listing the gateway's models failed")))
    })
}

async fn fetch_model_pages(config: &ProviderConfig) -> Result<Vec<Value>> {
    let http = super::http_client()?;
    let mut headers = config.headers();
    if config.protocol == Protocol::Anthropic
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("anthropic-version"))
    {
        headers.push((
            "anthropic-version".into(),
            super::anthropic::API_VERSION.into(),
        ));
    }
    let url = config.url("models");
    let mut models = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut page_url =
            reqwest::Url::parse(&url).with_context(|| format!("`{url}` is not a URL"))?;
        if config.protocol == Protocol::Anthropic {
            // The official API gives 20 a page unless asked for more.
            page_url.query_pairs_mut().append_pair("limit", "1000");
            if let Some(id) = &after {
                page_url.query_pairs_mut().append_pair("after_id", id);
            }
        }
        let mut request = http.get(page_url).timeout(Duration::from_secs(30));
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("asking {url} for its models"))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .with_context(|| format!("reading {url}'s model list"))?;
        if !status.is_success() {
            bail!(
                "{url} answered {status}: {}",
                crate::util::one_line(&body, 300)
            );
        }
        let page: Value =
            serde_json::from_str(&body).with_context(|| format!("{url} answered with no JSON"))?;
        let Some(data) = page.get("data").and_then(Value::as_array) else {
            bail!("{url} answered with no `data` list of models");
        };
        models.extend(data.iter().cloned());
        let last = page
            .get("last_id")
            .and_then(Value::as_str)
            .map(String::from);
        let more = page.get("has_more").and_then(Value::as_bool) == Some(true);
        if config.protocol != Protocol::Anthropic
            || !more
            || data.is_empty()
            || last.is_none()
            || last == after
        {
            return Ok(models);
        }
        after = last;
    }
}

/// `--name value` / `--name=value` options for the names in `valued`, and
/// `--name` alone for those in `flags` (with an empty value).
fn options<'a>(
    args: &[&'a str],
    valued: &[&str],
    flags: &[&str],
) -> Result<Vec<(&'a str, &'a str)>> {
    let mut found = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(option) = arg.strip_prefix("--") else {
            bail!("unexpected `{arg}`")
        };
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (option, None),
        };
        if flags.contains(&name) && value.is_none() {
            found.push((name, ""));
        } else if valued.contains(&name) {
            let value = value
                .or_else(|| args.next().copied())
                .ok_or_else(|| anyhow!("--{name} needs a value"))?;
            found.push((name, value));
        } else {
            bail!("unknown option `--{name}`");
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_edit_stores_endpoint_paths_stripped() {
        let edit = ProviderEdit {
            name: "relay".into(),
            protocol: Protocol::OpenAiChat,
            base_url: Some("https://api.openai.com/v1/chat/completions".into()),
            api_key: None,
            auth: None,
            headers: BTreeMap::new(),
        };
        let mut provider = Map::new();
        edit.apply(&mut provider).unwrap();
        assert_eq!(provider["base_url"], "https://api.openai.com/v1");

        // Editing another field keeps a stored pasted path normalized too.
        let edit = ProviderEdit {
            name: "relay".into(),
            protocol: Protocol::Anthropic,
            base_url: None,
            api_key: None,
            auth: None,
            headers: BTreeMap::new(),
        };
        let mut provider = Map::new();
        provider.insert(
            "base_url".into(),
            json!("https://api.anthropic.com/v1/messages"),
        );
        edit.apply(&mut provider).unwrap();
        assert_eq!(provider["base_url"], "https://api.anthropic.com/v1");
    }
}
