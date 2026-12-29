//! Provider (gateway) configuration.
//!
//! The settings file (`settings.rs`) declares the gateways to talk to and
//! which protocol each speaks. Models are addressed as `<provider>/<model>`:
//!
//! ```json
//! {
//!   "model": "relay-a/claude-opus-5",
//!   "subagent_model": "relay-b/gpt-5-mini",
//!   "effort": "xhigh",
//!   "providers": {
//!     "relay-a": {
//!       "protocol": "anthropic",
//!       "base_url": "https://relay-a.example.com",
//!       "api_key": "${RELAY_A_KEY}"
//!     },
//!     "relay-b": {
//!       "protocol": "openai-responses",
//!       "base_url": "https://relay-b.example.com/v1",
//!       "api_key": "${RELAY_B_KEY}",
//!       "models": { "gpt-5": { "extra_body": { "reasoning": { "effort": "high" } } } }
//!     }
//!   }
//! }
//! ```
//!
//! `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` and `OPENAI_API_KEY` add
//! implicit `anthropic` and `openai` providers when no provider of that name
//! is configured.
//!
//! `advisor_model` (or `$HARNESS_ADVISOR_MODEL`, `off` to turn it off) is
//! the model the main model consults at decision points, through the
//! Anthropic API's advisor tool: see [`super::advisor`].
//!
//! `effort` (also per model, or `$HARNESS_EFFORT`; default `medium` for DeepSeek, otherwise `high`) sets how
//! hard the model thinks: Anthropic `output_config.effort`, OpenAI
//! `reasoning.effort`.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::settings::Settings;
use crate::util::{expand_env, merge_json};

const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5";
const DEFAULT_MAX_TOKENS: u32 = 64_000;
const DEFAULT_CONTEXT_WINDOW: u32 = 200_000;
const DEFAULT_EFFORT: Effort = Effort::High;

pub(crate) fn is_deepseek(spec: &str) -> bool {
    spec.rsplit('/')
        .next()
        .unwrap_or(spec)
        .to_ascii_lowercase()
        .starts_with("deepseek-")
}
const OFFICIAL_ANTHROPIC_HOST: &str = "api.anthropic.com";
const OFFICIAL_OPENAI_HOST: &str = "api.openai.com";

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub enum Protocol {
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "openai-responses", alias = "openai", alias = "responses")]
    OpenAiResponses,
    #[serde(
        rename = "openai-chat",
        alias = "chat-completions",
        alias = "openai-completions",
        alias = "chat"
    )]
    OpenAiChat,
}

impl Protocol {
    /// The name used in config files.
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Anthropic => "anthropic",
            Protocol::OpenAiResponses => "openai-responses",
            Protocol::OpenAiChat => "openai-chat",
        }
    }
}

/// Reasoning effort, in Anthropic's levels (Claude Code's `/effort`).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    #[serde(rename = "xhigh")]
    XHigh,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 5] = [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::XHigh,
        Effort::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|e| e.as_str() == s.trim().to_ascii_lowercase())
            .ok_or_else(|| {
                let levels: Vec<&str> = Self::ALL.iter().map(|e| e.as_str()).collect();
                anyhow!("unknown effort `{s}` (one of {})", levels.join(", "))
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub enum AuthStyle {
    #[serde(rename = "x-api-key")]
    XApiKey,
    #[serde(rename = "bearer")]
    Bearer,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub protocol: Protocol,
    /// With or without a trailing `/v1`.
    pub base_url: String,
    pub api_key: Option<String>,
    /// Default: `x-api-key` for Anthropic, `bearer` for OpenAI.
    pub auth: Option<AuthStyle>,
    /// Kept in the settings but left out of the active providers and models
    /// when `false`. Default: `true`.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub max_tokens: Option<u32>,
    /// The models' context window, in tokens; the conversation is compacted
    /// before it fills up.
    pub context_window: Option<u32>,
    /// Merged into every request body; a `null` value removes a key.
    pub extra_body: Option<Map<String, Value>>,
    /// Anthropic only: server-side refusal fallbacks. Default: on for the
    /// official API, off for gateways.
    pub fallbacks: Option<bool>,
    /// Anthropic only: unbuffered tool-input streaming. Default as above.
    pub eager_input_streaming: Option<bool>,
    /// Anthropic only: images and PDFs a tool returns stay inside its
    /// `tool_result`, rather than follow the results as blocks of their
    /// own, which gateways that drop them from tool results still pass.
    /// Default as above.
    pub tool_result_media: Option<bool>,
    /// Anthropic: automatic prompt caching, default on. OpenAI: requests
    /// carry the conversation as `prompt_cache_key`, default on for the
    /// official API, off for gateways.
    pub prompt_cache: Option<bool>,
    /// Anthropic only: how long cached prompts are kept. Default: `5m`.
    pub prompt_cache_ttl: Option<CacheTtl>,
    /// Requests are gzip-compressed. Default: on for the official
    /// Anthropic API, off for gateways, many of which don't accept it.
    pub gzip: Option<bool>,
    /// Anthropic only: many MCP tools are found with the tool search tool
    /// rather than all sent in full. Default: on for the official API, off
    /// for gateways, whose models may not have it.
    pub tool_search: Option<bool>,
    /// Anthropic only: requests carry the advisor tool when an
    /// `advisor_model` is set. Default: on for the official API, off for
    /// gateways, which may not pass it on.
    pub advisor: Option<bool>,
    /// Which of the gateway's models `harness provider sync` lists.
    pub sync: Option<ModelFilter>,
    /// Per-model overrides; listed models are offered by `/model`.
    #[serde(default)]
    pub models: BTreeMap<String, ModelConfig>,
}

fn enabled_by_default() -> bool {
    true
}

/// Model names a gateway lists that `harness provider sync` takes: those
/// matching one of `include` (all, when it is empty) and none of
/// `exclude`. In a pattern, `*` stands for any run of characters (`/`
/// included) and `?` for one; case doesn't matter.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFilter {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl ModelFilter {
    pub fn admits(&self, model: &str) -> bool {
        let model = model.to_lowercase();
        let matches = |patterns: &[String]| {
            patterns
                .iter()
                .any(|p| crate::util::glob_match(&p.to_lowercase(), &model))
        };
        (self.include.is_empty() || matches(&self.include)) && !matches(&self.exclude)
    }
}

/// How long the Anthropic API keeps a cached prompt prefix after it was
/// last used: writing it costs 1.25 times the input price for 5 minutes,
/// twice that for an hour.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
pub enum CacheTtl {
    #[default]
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub max_tokens: Option<u32>,
    pub context_window: Option<u32>,
    pub effort: Option<Effort>,
    pub extra_body: Option<Map<String, Value>>,
    /// What its tokens cost, for `/usage`'s estimate.
    pub price: Option<Price>,
    /// Whether the model takes images and PDFs; true unless set to false.
    pub multimodal: Option<bool>,
    /// Whether adaptive reasoning is sent for this model. Defaults to true.
    pub thinking: Option<bool>,
}

/// A model's prices in dollars per million tokens. Without their own,
/// cache reads cost a tenth of the input price and cache writes 1.25 times
/// it (twice it for the one-hour cache), as on the Anthropic API.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl Price {
    const fn new(input: f64, output: f64, cache_read: f64) -> Self {
        Self {
            input,
            output,
            cache_read: Some(cache_read),
            cache_write: None,
        }
    }

    /// What `usage` costs, in dollars, with cache writes for `ttl`.
    pub fn cost(&self, usage: &super::Usage, ttl: Option<CacheTtl>) -> f64 {
        let write_factor = if ttl == Some(CacheTtl::OneHour) {
            2.0
        } else {
            1.25
        };
        let (read, write) = (
            self.cache_read.unwrap_or(self.input / 10.0),
            self.cache_write.unwrap_or(self.input * write_factor),
        );
        let uncached = usage
            .input_tokens
            .saturating_sub(usage.cache_read_tokens + usage.cache_write_tokens);
        let tokens = |n: u64, price: f64| n as f64 * price / 1_000_000.0;
        tokens(uncached, self.input)
            + tokens(usage.cache_read_tokens, read)
            + tokens(usage.cache_write_tokens, write)
            + tokens(usage.output_tokens, self.output)
    }
}

#[derive(Debug, Clone)]
pub struct Providers {
    /// Configured and implicit providers, enabled or not, as the settings
    /// hold them. Only enabled ones are resolved for requests.
    providers: BTreeMap<String, ProviderConfig>,
    /// A resolved `provider/model` spec.
    pub default_model: String,
    /// Spec for subagents without their own model; `None` means the
    /// caller's model.
    pub subagent_model: Option<String>,
    /// The advisor's model name, as the API takes it; `None` without one.
    pub advisor_model: Option<String>,
    /// The model that names conversations automatically; `None` follows the
    /// caller's model.
    pub title_model: Option<String>,
    /// Effort for models without their own `effort`.
    pub effort: Effort,
    configured_effort: Option<Effort>,
    /// `max_tokens` for providers and models without their own.
    max_tokens: Option<u32>,
    /// `context_window` for providers and models without their own.
    context_window: Option<u32>,
}

/// Everything needed to send one request: a provider plus a model on it.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub provider: &'a str,
    pub config: &'a ProviderConfig,
    pub model: &'a str,
    /// The configured effort; a session's `/effort` replaces it.
    pub effort: Effort,
    /// The top-level `max_tokens`, for providers and models without one.
    pub(super) default_max_tokens: Option<u32>,
    /// The top-level `context_window`, likewise.
    pub(super) default_context_window: Option<u32>,
    /// The advisor this request carries, if any: set by the client once it
    /// checked the pairing.
    pub advisor: Option<&'a str>,
    /// The conversation the request is for, if the client knows it.
    pub conversation: Option<&'a str>,
}

impl Providers {
    /// The providers in `settings`, with the environment described in the
    /// module docs.
    pub fn from_settings(settings: &Settings) -> Result<Self> {
        Self::from_parts(settings, &|name| {
            std::env::var(name).ok().filter(|v| !v.is_empty())
        })
    }

    /// Builds the provider set from settings and an environment lookup.
    pub fn from_parts(settings: &Settings, env: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let providers = Self::configured_with(settings, env);
        let mut effort = settings.effort;
        let mut max_tokens = settings.max_tokens;
        if let Some(level) = env("HARNESS_EFFORT") {
            effort = Some(Effort::parse(&level).context("HARNESS_EFFORT")?);
        }
        if let Some(n) = env("HARNESS_MAX_TOKENS") {
            max_tokens = Some(n.trim().parse().context("HARNESS_MAX_TOKENS")?);
        }
        if providers.is_empty() {
            bail!(
                "no LLM provider configured: set ANTHROPIC_API_KEY (or OPENAI_API_KEY), or add a gateway \
                 with `harness provider add <name>`"
            );
        }
        if providers.values().all(|p| !p.enabled) {
            bail!("all LLM providers are disabled; enable one to use a model");
        }

        let mut this = Self {
            providers,
            default_model: String::new(),
            subagent_model: None,
            advisor_model: env("HARNESS_ADVISOR_MODEL").map_or_else(
                || {
                    settings
                        .advisor_model
                        .as_deref()
                        .and_then(super::advisor::parse)
                },
                |m| super::advisor::parse(&m),
            ),
            title_model: None,
            effort: effort.unwrap_or(DEFAULT_EFFORT),
            configured_effort: effort,
            max_tokens,
            context_window: settings.context_window,
        };
        // A configured subagent model names a model on a provider, so a bare
        // name goes to the same provider the default model resolves on.
        let requested = env("HARNESS_MODEL").or_else(|| {
            settings
                .model
                .clone()
                .filter(|spec| !this.is_disabled_spec(spec))
                .or_else(|| this.fallback_default(settings))
        });
        let requested = requested.ok_or_else(|| {
            anyhow!("no default model: set one with `harness provider default <provider>/<model>`, or HARNESS_MODEL")
        })?;
        // A bare model name (e.g. HARNESS_MODEL=claude-opus-5) goes to the
        // sole enabled provider, or to `anthropic` when there are several.
        let bare_provider = match this.enabled_names()[..] {
            [only] => Some(only.to_string()),
            _ => this
                .providers
                .get("anthropic")
                .filter(|p| p.enabled)
                .map(|_| "anthropic".to_string()),
        };
        this.default_model = this.resolve_spec(&requested, bare_provider.as_deref())?;
        if let Some(spec) = env("HARNESS_SUBAGENT_MODEL").or(settings.subagent_model.clone())
            && !this.is_disabled_spec(&spec)
        {
            this.subagent_model = Some(this.resolve_spec(&spec, None)?);
        }
        // A stale or invalid title model falls back to the caller's model
        // instead of making the provider setup unusable.
        if let Some(spec) = settings
            .title_model
            .clone()
            .filter(|s| !this.is_disabled_spec(s))
        {
            this.title_model = this.resolve_spec(&spec, None).ok();
        }
        Ok(this)
    }

    /// The configured and implicit providers, expanded, whether enabled or
    /// not and without resolving a default model.
    pub fn configured(settings: &Settings) -> BTreeMap<String, ProviderConfig> {
        Self::configured_with(settings, &|name| {
            std::env::var(name).ok().filter(|v| !v.is_empty())
        })
    }

    fn configured_with(
        settings: &Settings,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> BTreeMap<String, ProviderConfig> {
        let mut providers = settings.providers.clone();
        for p in providers.values_mut() {
            p.expand();
        }

        let anthropic_key = env("ANTHROPIC_API_KEY").map(|k| (k, AuthStyle::XApiKey));
        let anthropic_auth =
            anthropic_key.or(env("ANTHROPIC_AUTH_TOKEN").map(|t| (t, AuthStyle::Bearer)));
        if let Some((key, auth)) = anthropic_auth
            && !providers.contains_key("anthropic")
        {
            providers.insert(
                "anthropic".into(),
                ProviderConfig::implicit(
                    Protocol::Anthropic,
                    env("ANTHROPIC_BASE_URL")
                        .unwrap_or_else(|| format!("https://{OFFICIAL_ANTHROPIC_HOST}")),
                    key,
                    auth,
                ),
            );
        }
        if let Some(key) = env("OPENAI_API_KEY")
            && !providers.contains_key("openai")
        {
            providers.insert(
                "openai".into(),
                ProviderConfig::implicit(
                    Protocol::OpenAiResponses,
                    env("OPENAI_BASE_URL").unwrap_or_else(|| "https://api.openai.com/v1".into()),
                    key,
                    AuthStyle::Bearer,
                ),
            );
        }
        providers
    }

    fn is_disabled_spec(&self, spec: &str) -> bool {
        spec.trim()
            .split_once('/')
            .is_some_and(|(provider, _)| self.providers.get(provider).is_some_and(|p| !p.enabled))
    }

    /// Without an explicit default: the implicit Anthropic provider's
    /// default model, or the first model listed on an enabled provider.
    fn fallback_default(&self, settings: &Settings) -> Option<String> {
        if !settings.providers.contains_key("anthropic") && self.enabled("anthropic") {
            return Some(format!("anthropic/{DEFAULT_ANTHROPIC_MODEL}"));
        }
        self.providers
            .iter()
            .filter(|(_, p)| p.enabled)
            .find_map(|(name, p)| p.models.keys().next().map(|m| format!("{name}/{m}")))
    }

    /// Normalizes a spec to `provider/model`. The part before the first `/`
    /// names a provider only if one is configured and enabled under that
    /// name; otherwise the whole spec is a model on `default_provider` (or
    /// the default model's provider), so gateway model names containing /
    /// still work.
    pub fn resolve_spec(&self, spec: &str, default_provider: Option<&str>) -> Result<String> {
        let spec = spec.trim();
        if let Some((provider, model)) = spec.split_once('/')
            && self.providers.get(provider).is_some_and(|p| p.enabled)
        {
            if model.is_empty() {
                bail!("model spec `{spec}` names no model");
            }
            return Ok(spec.to_string());
        }
        let provider = default_provider
            .or_else(|| self.default_model.split_once('/').map(|(p, _)| p))
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "`{spec}` does not start with a configured provider ({}); use <provider>/<model>",
                    self.enabled_names().join(", ")
                )
            })?;
        Ok(format!("{provider}/{spec}"))
    }

    /// The provider and model for a resolved spec.
    pub fn target<'a>(&'a self, spec: &'a str) -> Result<Target<'a>> {
        let (provider, model) = spec
            .split_once('/')
            .filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
            .ok_or_else(|| anyhow!("unresolved model spec `{spec}`"))?;
        let config = self
            .providers
            .get(provider)
            .filter(|p| p.enabled)
            .ok_or_else(|| {
                self.providers.get(provider).map_or_else(
                    || anyhow!("unknown provider `{provider}`"),
                    |_| anyhow!("provider `{provider}` is disabled"),
                )
            })?;
        let effort = config
            .models
            .get(model)
            .and_then(|m| m.effort)
            .or(self.configured_effort)
            .unwrap_or_else(|| {
                if is_deepseek(model) {
                    Effort::Medium
                } else {
                    self.effort
                }
            });
        Ok(Target {
            provider,
            config,
            model,
            effort,
            default_max_tokens: self.max_tokens,
            default_context_window: self.context_window,
            advisor: None,
            conversation: None,
        })
    }

    /// Every configured provider, enabled or not.
    pub fn names(&self) -> Vec<&str> {
        self.providers.keys().map(String::as_str).collect()
    }

    /// The providers that take part in resolution and requests.
    pub fn enabled_names(&self) -> Vec<&str> {
        self.providers
            .iter()
            .filter(|(_, p)| p.enabled)
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Every `provider/model` listed on an enabled provider, for `/model`.
    pub fn listed_models(&self) -> Vec<String> {
        self.providers
            .iter()
            .filter(|(_, p)| p.enabled)
            .flat_map(|(p, c)| c.models.keys().map(move |m| format!("{p}/{m}")))
            .collect()
    }

    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.providers.get(name)
    }

    pub fn enabled(&self, name: &str) -> bool {
        self.providers.get(name).is_some_and(|p| p.enabled)
    }

    /// What tokens of the model `spec` cost, and how long its cache keeps
    /// them, if the price is configured or known.
    pub fn price(&self, spec: &str) -> Option<(Price, Option<CacheTtl>)> {
        let target = self.target(spec).ok()?;
        let price = target
            .model_config()
            .and_then(|m| m.price)
            .or_else(|| known_price(target.model))?;
        Some((price, target.cache_ttl()))
    }

    pub fn protocol_of(&self, provider: &str) -> Option<Protocol> {
        self.providers
            .get(provider)
            .filter(|p| p.enabled)
            .map(|p| p.protocol)
    }
}

impl ProviderConfig {
    fn implicit(protocol: Protocol, base_url: String, key: String, auth: AuthStyle) -> Self {
        Self {
            protocol,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: Some(key),
            auth: Some(auth),
            enabled: true,
            headers: BTreeMap::new(),
            max_tokens: None,
            context_window: None,
            extra_body: None,
            fallbacks: None,
            eager_input_streaming: None,
            tool_result_media: None,
            prompt_cache: None,
            prompt_cache_ttl: None,
            gzip: None,
            tool_search: None,
            advisor: None,
            sync: None,
            models: BTreeMap::new(),
        }
    }

    /// Expands `${VAR}` in the base URL, key and headers, as the settings
    /// file may hold them.
    pub fn expand(&mut self) {
        self.base_url = expand_env(&self.base_url).trim_end_matches('/').to_string();
        self.api_key = self
            .api_key
            .as_deref()
            .map(expand_env)
            .filter(|k| !k.is_empty());
        for v in self.headers.values_mut() {
            *v = expand_env(v);
        }
    }

    fn is_official_anthropic(&self) -> bool {
        self.host() == OFFICIAL_ANTHROPIC_HOST
    }

    fn is_official_openai(&self) -> bool {
        self.host() == OFFICIAL_OPENAI_HOST
    }

    fn host(&self) -> &str {
        let host = self.base_url.split("://").nth(1).unwrap_or(&self.base_url);
        host.split(['/', ':']).next().unwrap_or_default()
    }

    /// `{base_url}/v1/{path}`, not doubling a `/v1` already in `base_url`.
    pub fn url(&self, path: &str) -> String {
        let base = &self.base_url;
        if base.ends_with("/v1") {
            format!("{base}/{path}")
        } else {
            format!("{base}/v1/{path}")
        }
    }

    /// Restrict automatic session disclosure to the official Go routes.
    fn opencode_go(&self) -> bool {
        reqwest::Url::parse(&self.base_url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("opencode.ai")
                && ["/inference/go", "/zen/go"].iter().any(|prefix| {
                    url.path()
                        .strip_prefix(prefix)
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
                })
        })
    }

    pub(super) fn needs_session(&self) -> bool {
        self.opencode_go() || self.headers.values().any(|v| v.contains("{{session_id}}"))
    }

    /// Discovery has no chat context. Use a separate ID for all its pages.
    pub fn headers(&self) -> Vec<(String, String)> {
        let id = self.needs_session().then(crate::session::new_id);
        self.headers_for(id.as_deref())
    }

    fn headers_for(&self, conversation: Option<&str>) -> Vec<(String, String)> {
        let mut headers = Vec::new();
        let has = |name: &str| self.headers.keys().any(|k| k.eq_ignore_ascii_case(name));
        if let Some(key) = &self.api_key {
            let default = match self.protocol {
                Protocol::Anthropic => AuthStyle::XApiKey,
                Protocol::OpenAiResponses | Protocol::OpenAiChat => AuthStyle::Bearer,
            };
            match self.auth.unwrap_or(default) {
                AuthStyle::XApiKey if !has("x-api-key") => {
                    headers.push(("x-api-key".into(), key.clone()))
                }
                AuthStyle::Bearer if !has("authorization") => {
                    headers.push(("authorization".into(), format!("Bearer {key}")))
                }
                _ => {}
            }
        }
        if let Some(id) = conversation
            && self.opencode_go()
            && !has("x-opencode-session")
        {
            headers.push(("x-opencode-session".into(), id.to_owned()));
        }
        headers.extend(self.headers.iter().map(|(k, v)| {
            (
                k.clone(),
                v.replace("{{session_id}}", conversation.unwrap_or_default()),
            )
        }));
        headers
    }
}

impl Target<'_> {
    pub fn spec(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    fn model_config(&self) -> Option<&ModelConfig> {
        self.config.models.get(self.model)
    }

    pub fn max_tokens(&self) -> u32 {
        self.model_config()
            .and_then(|m| m.max_tokens)
            .or(self.config.max_tokens)
            .or(self.default_max_tokens)
            .unwrap_or_else(|| match self.effort {
                Effort::Low if is_deepseek(self.model) => 8_192,
                // On long inputs the model can spend the entire 16K on
                // reasoning. Keep the main and summary request caps identical.
                Effort::Medium if is_deepseek(self.model) => {
                    if self.context_window() >= 256_000 {
                        32_768
                    } else {
                        16_384
                    }
                }
                _ => DEFAULT_MAX_TOKENS,
            })
    }

    pub fn context_window(&self) -> u32 {
        self.model_config()
            .and_then(|m| m.context_window)
            .or(self.config.context_window)
            .or(self.default_context_window)
            .or_else(|| known_context_window(self.model))
            .unwrap_or(DEFAULT_CONTEXT_WINDOW)
    }

    /// Applies the provider's, then the model's, `extra_body` to `body`.
    pub fn apply_extra_body(&self, body: &mut Value) {
        for extra in [
            self.config.extra_body.as_ref(),
            self.model_config().and_then(|m| m.extra_body.as_ref()),
        ]
        .into_iter()
        .flatten()
        {
            merge_json(body, &Value::Object(extra.clone()));
        }
    }

    pub fn fallbacks(&self) -> bool {
        self.config
            .fallbacks
            .unwrap_or_else(|| self.config.is_official_anthropic())
    }

    pub fn eager_input_streaming(&self) -> bool {
        self.config
            .eager_input_streaming
            .unwrap_or_else(|| self.config.is_official_anthropic())
    }

    pub fn tool_result_media(&self) -> bool {
        self.config
            .tool_result_media
            .unwrap_or_else(|| self.config.is_official_anthropic())
    }

    /// Whether the model takes images and PDFs: true unless the model's
    /// `multimodal` is set to false.
    pub fn multimodal(&self) -> bool {
        self.model_config()
            .and_then(|m| m.multimodal)
            .unwrap_or(true)
    }

    pub fn thinking(&self) -> bool {
        self.model_config().and_then(|m| m.thinking).unwrap_or(true)
    }

    pub fn prompt_cache(&self) -> bool {
        match self.config.protocol {
            Protocol::Anthropic => self.config.prompt_cache.unwrap_or(true),
            // Gateways may refuse a parameter they do not know.
            Protocol::OpenAiResponses | Protocol::OpenAiChat => self
                .config
                .prompt_cache
                .unwrap_or_else(|| self.config.is_official_openai()),
        }
    }

    /// Whether reasoning goes back as plain text when the gateway gives no
    /// encrypted copy. DeepSeek needs the reasoning of every earlier step in
    /// a conversation with tools; without it the model plans from scratch
    /// after each call and looks up again what it had worked out.
    pub fn plain_reasoning(&self) -> bool {
        is_deepseek(self.model) && !self.config.is_official_openai()
    }

    /// OpenAI only: the `prompt_cache_key` the request carries.
    pub fn prompt_cache_key(&self) -> Option<&str> {
        (matches!(
            self.config.protocol,
            Protocol::OpenAiResponses | Protocol::OpenAiChat
        ) && self.prompt_cache())
        .then_some(self.conversation)
        .flatten()
    }

    /// How long the prompt cache keeps the conversation, when it is on.
    pub fn cache_ttl(&self) -> Option<CacheTtl> {
        (self.config.protocol == Protocol::Anthropic && self.prompt_cache())
            .then(|| self.config.prompt_cache_ttl.unwrap_or_default())
    }

    pub fn gzip(&self) -> bool {
        self.config
            .gzip
            .unwrap_or_else(|| self.config.is_official_anthropic())
    }

    pub fn tool_search(&self) -> bool {
        self.config.protocol == Protocol::Anthropic
            && self
                .config
                .tool_search
                .unwrap_or_else(|| self.config.is_official_anthropic())
    }

    /// Whether this provider's requests may carry the advisor tool.
    pub fn advisor_allowed(&self) -> bool {
        self.config.protocol == Protocol::Anthropic
            && self
                .config
                .advisor
                .unwrap_or_else(|| self.config.is_official_anthropic())
    }

    pub fn url(&self, path: &str) -> String {
        self.config.url(path)
    }

    pub fn headers(&self) -> Vec<(String, String)> {
        self.config.headers_for(self.conversation)
    }
}

/// The list price of a well-known model, named as for
/// [`known_context_window`].
fn known_price(model: &str) -> Option<Price> {
    let name = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let claude = name
        .find("claude-")
        .map(|at| &name[at + "claude-".len()..])?;
    const PRICES: [(&str, Price); 11] = [
        ("fable-5-1", Price::new(10.0, 50.0, 0.25)),
        ("mythos-5-1", Price::new(10.0, 50.0, 0.25)),
        ("fable-", Price::new(10.0, 50.0, 1.0)),
        ("opus-5-5", Price::new(4.0, 20.0, 0.2)),
        ("opus-5", Price::new(5.0, 25.0, 0.5)),
        ("opus-4-", Price::new(5.0, 25.0, 0.5)),
        ("sonnet-5", Price::new(2.0, 10.0, 0.2)),
        ("sonnet-4-6", Price::new(3.0, 15.0, 0.3)),
        ("sonnet-4", Price::new(3.0, 15.0, 0.3)),
        ("haiku-5", Price::new(0.1, 0.5, 0.01)),
        ("haiku-4-5", Price::new(1.0, 5.0, 0.1)),
    ];
    PRICES
        .iter()
        .find(|(prefix, _)| claude.starts_with(prefix))
        .map(|(_, price)| *price)
}

/// The context window of a well-known model, by its name as the official
/// APIs give it, also behind a gateway's prefix (`anthropic/claude-…`,
/// Bedrock's `us.anthropic.claude-…`) or with a date or tag after it.
fn known_context_window(model: &str) -> Option<u32> {
    let name = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let name = name.find("claude-").map_or(name.as_str(), |at| &name[at..]);
    const MILLION: u32 = 1_000_000;
    let window = if let Some(claude) = name.strip_prefix("claude-") {
        let one_million = [
            "opus-4-6",
            "opus-4-7",
            "opus-4-8",
            "opus-5",
            "sonnet-4-6",
            "sonnet-5",
            "haiku-5",
            "fable-",
            "mythos-",
        ];
        if one_million.iter().any(|p| claude.starts_with(p)) {
            MILLION
        } else {
            200_000
        }
    } else if name.starts_with("gpt-5") {
        400_000
    } else if name.starts_with("gpt-4.1") {
        1_047_576
    } else if name.starts_with("o3") || name.starts_with("o4-mini") {
        200_000
    } else {
        return None;
    };
    Some(window)
}

#[cfg(test)]
mod request_header_tests {
    use super::*;

    #[test]
    fn go_routing_is_scoped_to_official_endpoints_and_respects_overrides() {
        for protocol in [
            Protocol::Anthropic,
            Protocol::OpenAiResponses,
            Protocol::OpenAiChat,
        ] {
            let mut p = ProviderConfig::implicit(
                protocol,
                "https://opencode.ai/inference/go/openai/v1".into(),
                "key".into(),
                AuthStyle::Bearer,
            );
            let session = |p: &ProviderConfig, id: &str| {
                p.headers_for(Some(id))
                    .into_iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("x-opencode-session"))
                    .map(|(_, v)| v)
                    .collect::<Vec<_>>()
            };
            assert_eq!(session(&p, "first"), ["first"]);
            assert_eq!(session(&p, "second"), ["second"]);
            p.headers
                .insert("X-OpenCode-Session".into(), "custom-{{session_id}}".into());
            assert_eq!(session(&p, "first"), ["custom-first"]);
            p.headers.clear();
            for url in [
                "https://opencode.ai/inference/gopher",
                "https://opencode.ai.example/inference/go",
                "https://opencode.ai@other.example/inference/go",
                "https://api.openai.com/v1",
            ] {
                p.base_url = url.into();
                assert!(session(&p, "private").is_empty());
            }
        }
    }
}
