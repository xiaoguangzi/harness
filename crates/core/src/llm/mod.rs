//! LLM access through configurable gateways.
//!
//! The conversation is stored in Anthropic Messages shape (raw JSON content
//! blocks); each protocol backend converts it for its API and converts the
//! streamed response back:
//!
//! - [`anthropic`]: the Anthropic Messages API (`POST /v1/messages`).
//! - [`openai`]: the OpenAI Responses API (`POST /v1/responses`).
//! - [`openai_chat`]: the OpenAI Chat Completions API (`POST /v1/chat/completions`).
//!
//! Assistant messages remember which `provider/model` produced them, so
//! model-bound blocks (Anthropic `thinking`, OpenAI reasoning items) are
//! only ever sent back to that same model.

pub mod advisor;
mod anthropic;
pub mod config;
mod http;
pub mod manage;
mod openai;
mod openai_chat;
pub(crate) mod trace;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

pub use config::{Effort, Protocol, Providers};

/// One conversation turn. `content` is a list of raw content blocks.
#[derive(Debug, Clone)]
pub struct Message {
    pub role: &'static str,
    pub content: Vec<Value>,
    /// For assistant turns: the `provider/model` that produced it.
    pub source: Option<String>,
    /// For assistant turns: when the reply finished, as Unix seconds.
    pub at: Option<u64>,
}

impl Message {
    pub fn user(content: Vec<Value>) -> Self {
        Self {
            role: "user",
            content,
            source: None,
            at: None,
        }
    }
}

/// Copies content blocks with images and PDFs (inside tool results too)
/// replaced by text placeholders, for a model without multimodal input.
pub(crate) fn omit_media(blocks: &[Value]) -> Vec<Value> {
    fn one(block: &Value) -> Value {
        match block["type"].as_str().unwrap_or("") {
            "image" => {
                json!({"type": "text", "text": "[image omitted: this model does not support multimodal input]"})
            }
            "document" => {
                json!({"type": "text", "text": "[document omitted: this model does not support multimodal input]"})
            }
            _ => block.clone(),
        }
    }
    blocks
        .iter()
        .map(|block| {
            if block["type"] == "tool_result"
                && let Some(items) = block["content"].as_array()
            {
                let mut copy = block.clone();
                copy["content"] = Value::Array(items.iter().map(one).collect());
                return copy;
            }
            one(block)
        })
        .collect()
}

/// Incremental output surfaced while a response streams in.
pub enum StreamEvent<'a> {
    /// A new HTTP attempt, including retries and protocol fallbacks.
    RequestStart,
    /// Bytes of the SSE response body before parsing, including keepalives.
    ResponseBytes(usize),
    TextDelta(&'a str),
    TextEnd,
    /// A fragment of the model's reasoning; empty when a reasoning block
    /// starts whose text is not shown.
    ThinkingDelta(&'a str),
    /// The model started writing a call to the named tool.
    ToolInputStart(&'a str),
    /// A fragment of the tool call's JSON input, as it streams in.
    ToolInputDelta(&'a str),
    /// Token counts of a request that failed partway, as far as the stream
    /// got; a finished request carries them in [`Response::usage`] instead.
    PartialUsage(Usage),
    /// The request failed or its response broke off (`error` says why),
    /// and it is sent again after `wait`: what streamed so far is void, and
    /// the response starts over. `attempt` counts from 1 to `max`.
    Retry {
        error: &'a anyhow::Error,
        attempt: u32,
        max: u32,
        wait: Duration,
    },
    /// The model called the advisor, the model named: the response pauses
    /// while it reads the conversation.
    AdvisorStart(&'a str),
    /// The advisor answered.
    AdvisorResult(advisor::Outcome),
    /// The API refused the advisor (`reason` says why); the request was
    /// sent again without it, and so are later ones on this model.
    AdvisorRefused(&'a str),
}

/// Why a response broke off, in one line: how far its stream got and the
/// underlying cause, without the layers between.
pub fn retry_reason(error: &anyhow::Error) -> String {
    match error.chain().count() {
        1 => error.to_string(),
        _ => format!("{error}: {}", error.root_cause()),
    }
}

/// A tool as offered to the model, independent of protocol.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// Whether the tool validates its own input strictly, so the API may
    /// stream it unbuffered (Anthropic `eager_input_streaming`).
    pub eager_input_streaming: bool,
    /// Whether the model loads it with `tool_search` before calling it
    /// (Anthropic `defer_loading`); other protocols send it in full.
    pub defer_loading: bool,
}

/// A complete response, normalized to Anthropic vocabulary.
#[derive(Debug, Default)]
pub struct Response {
    /// Content blocks to append to the history as the assistant turn.
    pub content: Vec<Value>,
    /// `end_turn`, `tool_use`, `max_tokens`, `refusal`, ...
    pub stop_reason: Option<String>,
    pub stop_details: Option<Value>,
    /// `tool_use` id -> raw input text, for tool calls whose streamed input
    /// was not a valid JSON object. Their `input` in `content` is `{}`.
    pub invalid_tool_inputs: HashMap<String, String>,
    /// Token counts, when the gateway reports them. They leave out the
    /// advisor's, which [`Response::advisor_usage`] has.
    pub usage: Option<Usage>,
    /// Only populated from provider accounting, never inferred from text.
    pub reasoning_tokens: Option<u64>,
    /// What the advisor's consultations in this response used, by the
    /// advisor's `provider/model`.
    pub advisor_usage: Vec<(String, Usage)>,
    /// The size of the context after this response, in tokens, when it
    /// differs from [`Usage::input_tokens`] plus output. Advisor usage can
    /// combine several requests, and stateless responses can omit reasoning
    /// from the next request.
    pub context_tokens: Option<u64>,
}

impl Response {
    /// The size of the context after this response, in tokens.
    pub fn context(&self) -> Option<u64> {
        self.context_tokens
            .or_else(|| self.usage.map(|u| u.input_tokens + u.output_tokens))
    }
}

/// Token counts of one request.
#[derive(Debug, Default, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    /// Every input token, cached or not: the size of the context sent.
    pub input_tokens: u64,
    /// The part of `input_tokens` read from the prompt cache.
    pub cache_read_tokens: u64,
    /// The part of `input_tokens` written to the prompt cache.
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
}

/// Per-attempt diagnostics. Calls made by an observer use `create` directly
/// so a model-backed hook cannot observe itself recursively.
#[async_trait::async_trait]
pub(crate) trait Attempts: Sync {
    async fn before(&self);
    async fn after(&self, result: &Result<Response>);
}

/// The HTTP client requests to the providers go through.
fn http_client() -> Result<reqwest::Client> {
    // Gateways that pool subscriptions for several agents (magpie, for one)
    // tell their usage apart by it; a provider's `headers` can still set
    // another.
    reqwest::Client::builder()
        .user_agent(concat!("harness/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(300))
        .build()
        .context("building HTTP client")
}

/// A handle on one model at one provider. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    providers: Arc<Providers>,
    spec: String,
    /// Set by `/effort`; replaces the configured effort for every model.
    effort: Option<Effort>,
    /// Session override: unset uses config; `Some(None)` follows the main model.
    subagent_model: Option<Option<String>>,
    /// Session override of the advisor: unset uses config; `Some(None)`
    /// is off.
    advisor: Option<Option<String>>,
    /// The conversation the requests are for, which an OpenAI provider gets
    /// as `prompt_cache_key`.
    conversation: Option<Arc<str>>,
}

/// Whether requests carry the advisor, and if not, why.
#[derive(Debug, PartialEq)]
pub enum AdvisorState<'a> {
    Off,
    On(&'a str),
    /// One is chosen, `model`, but this model's requests go without it.
    Unused {
        model: &'a str,
        reason: String,
    },
}

impl Client {
    /// A client for the providers' default model.
    pub fn new(providers: Providers) -> Result<Self> {
        let spec = providers.default_model.clone();
        Ok(Self {
            http: http_client()?,
            providers: Arc::new(providers),
            spec,
            effort: None,
            subagent_model: None,
            advisor: None,
            conversation: None,
        })
    }

    /// This client, for requests of the conversation `id`: requests with
    /// one key are routed to where their prefix is cached (OpenAI's
    /// `prompt_cache_key`, which Codex derives from its session too).
    pub fn for_conversation(&self, id: &str) -> Self {
        Self {
            conversation: Some(id.into()),
            ..self.clone()
        }
    }

    /// The `provider/model` this client talks to.
    pub fn spec(&self) -> &str {
        &self.spec
    }

    pub fn providers(&self) -> &Providers {
        &self.providers
    }

    /// Whether the model can take images and PDFs.
    pub fn multimodal(&self) -> bool {
        self.providers
            .target(&self.spec)
            .is_ok_and(|target| target.multimodal())
    }

    /// A client for another model. A spec without a known provider prefix
    /// is a model on this client's provider.
    pub fn switch(&self, spec: &str) -> Result<Self> {
        let provider = self.spec.split_once('/').map(|(p, _)| p);
        let spec = self.providers.resolve_spec(spec, provider)?;
        self.switch_resolved(&spec)
    }

    /// Stored task models are already qualified. A removed provider must
    /// never become part of a model ID on a different gateway.
    pub fn switch_resolved(&self, spec: &str) -> Result<Self> {
        self.providers.target(spec)?;
        Ok(Self {
            spec: spec.to_owned(),
            ..self.clone()
        })
    }

    /// The same model and `/effort` on a changed provider setup, or its
    /// default model if this one's provider is gone.
    pub fn with_providers(&self, providers: Providers) -> Self {
        let spec = if providers.target(&self.spec).is_ok() {
            self.spec.clone()
        } else {
            providers.default_model.clone()
        };
        let subagent_model = self.subagent_model.clone().filter(|model| {
            model
                .as_ref()
                .is_none_or(|spec| providers.target(spec).is_ok())
        });
        Self {
            providers: Arc::new(providers),
            spec,
            subagent_model,
            ..self.clone()
        }
    }

    /// The default for new subagents without an agent-specific model.
    pub fn subagent_model(&self) -> Option<&str> {
        match &self.subagent_model {
            Some(model) => model.as_deref(),
            None => self.providers.subagent_model.as_deref(),
        }
    }

    /// Chooses a subagent model for this session, or follows the main model.
    pub fn set_subagent_model(&mut self, model: Option<&str>) -> Result<()> {
        let model = model
            .map(|spec| self.switch(spec).map(|client| client.spec))
            .transpose()?;
        self.subagent_model = Some(model);
        Ok(())
    }

    /// The advisor chosen for this session, or configured.
    pub fn advisor_model(&self) -> Option<&str> {
        match &self.advisor {
            Some(model) => model.as_deref(),
            None => self.providers.advisor_model.as_deref(),
        }
    }

    /// Chooses the advisor for this session (an alias or model name), or
    /// turns it off with `None`. Kept across [`Client::switch`], and for the
    /// subagents, which check the pairing against their own model.
    pub fn set_advisor(&mut self, model: Option<&str>) {
        self.advisor = Some(model.and_then(advisor::parse));
    }

    /// The same client without the advisor, for requests that need no
    /// guidance (a prompt hook's question).
    pub fn without_advisor(&self) -> Self {
        Self {
            advisor: Some(None),
            ..self.clone()
        }
    }

    /// Whether this model's requests carry the advisor.
    pub fn advisor_state(&self) -> AdvisorState<'_> {
        let Some(model) = self.advisor_model() else {
            return AdvisorState::Off;
        };
        let Ok(target) = self.providers.target(&self.spec) else {
            return AdvisorState::Off;
        };
        let unused = |reason: String| AdvisorState::Unused { model, reason };
        if target.config.protocol != Protocol::Anthropic {
            let api = match target.config.protocol {
                Protocol::Anthropic => "Anthropic Messages API",
                Protocol::OpenAiResponses => "OpenAI Responses API",
                Protocol::OpenAiChat => "OpenAI Chat Completions API",
            };
            return unused(format!(
                "{} speaks the {api}; the advisor needs the Anthropic API",
                target.provider
            ));
        }
        if !target.advisor_allowed() {
            return unused(format!(
                "{} is a gateway: set \"advisor\": true on it if it passes the advisor tool on to the Anthropic API",
                target.provider
            ));
        }
        if !advisor::accepts(target.model, model) {
            return unused(format!(
                "{model} cannot advise {}: the advisor must be a Claude model at least as capable",
                target.model
            ));
        }
        if anthropic::advisor_refused(&target, model) {
            return unused(format!(
                "the API refused it as the advisor of {}",
                target.model
            ));
        }
        AdvisorState::On(model)
    }

    pub fn effort_override(&self) -> Option<Effort> {
        self.effort
    }

    /// The effort requests are sent with.
    pub fn effort(&self) -> Effort {
        self.effort
            .or_else(|| self.providers.target(&self.spec).ok().map(|t| t.effort))
            .unwrap_or(self.providers.effort)
    }

    /// The output cap requests are sent with.
    pub fn max_tokens(&self) -> u64 {
        self.providers
            .target(&self.spec)
            .map_or(0, |mut t| {
                t.effort = self.effort.unwrap_or(t.effort);
                t.max_tokens()
            })
            .into()
    }

    /// The model's context window in tokens, as configured.
    pub fn context_window(&self) -> u64 {
        self.providers
            .target(&self.spec)
            .map_or(u32::MAX, |t| t.context_window())
            .into()
    }

    /// Whether this model's requests may defer tools for `tool_search`
    /// to load: an Anthropic provider with `tool_search` on, which has not
    /// refused it.
    pub fn tool_search(&self) -> bool {
        self.providers
            .target(&self.spec)
            .is_ok_and(|t| anthropic::defers(&t))
    }

    /// Overrides the configured effort, or restores it with `None`. Kept
    /// across [`Client::switch`].
    pub fn set_effort(&mut self, effort: Option<Effort>) {
        self.effort = effort;
    }

    /// Sends a streaming request and assembles the final response, calling
    /// `on_event` as text arrives. A request that fails in passing (the
    /// connection drops, the API is overloaded or rate-limited, the response
    /// breaks off midway) is sent again, after a [`StreamEvent::Retry`];
    /// nothing has acted on it yet.
    pub async fn create(
        &self,
        system: &str,
        tools: &[ToolDef],
        messages: &[Message],
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<Response> {
        self.create_observed(
            system,
            tools,
            messages,
            on_event,
            None,
            &mut trace::Trace::default(),
        )
        .await
    }

    pub(crate) async fn create_observed(
        &self,
        system: &str,
        tools: &[ToolDef],
        messages: &[Message],
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
        attempts: Option<&dyn Attempts>,
        trace: &mut trace::Trace,
    ) -> Result<Response> {
        let mut target = self.providers.target(&self.spec)?;
        target.effort = self.effort.unwrap_or(target.effort);
        if let AdvisorState::On(model) = self.advisor_state() {
            target.advisor = Some(model);
        }
        // Standalone requests (e.g. background summaries) may have no
        // conversation. Allocate once so all retries use the same ID.
        let standalone;
        target.conversation = self.conversation.as_deref().filter(|id| !id.is_empty());
        if target.conversation.is_none() && target.config.needs_session() {
            standalone = crate::session::new_id();
            target.conversation = Some(&standalone);
        }
        let mut attempt = 0;
        loop {
            if let Some(attempts) = attempts {
                let start = std::time::Instant::now();
                attempts.before().await;
                trace.hooks_ms += trace::ms(start.elapsed());
            }
            let result = match target.config.protocol {
                Protocol::Anthropic => {
                    anthropic::create(
                        &self.http, &target, system, tools, messages, on_event, trace,
                    )
                    .await
                }
                Protocol::OpenAiResponses => {
                    openai::create(
                        &self.http, &target, system, tools, messages, on_event, trace,
                    )
                    .await
                }
                Protocol::OpenAiChat => {
                    openai_chat::create(
                        &self.http, &target, system, tools, messages, on_event, trace,
                    )
                    .await
                }
            };
            trace.finish(result.as_ref().err().map(http::stream_failure));
            if let Ok(response) = &result {
                trace.reasoning_tokens = response.reasoning_tokens;
                trace.stop_reason.clone_from(&response.stop_reason);
            }
            if let Some(attempts) = attempts {
                let start = std::time::Instant::now();
                attempts.after(&result).await;
                trace.hooks_ms += trace::ms(start.elapsed());
            }
            match result {
                Err(error) => {
                    let Some((wait, max)) = http::retry_delay(&error, attempt + 1) else {
                        return Err(error);
                    };
                    attempt += 1;
                    on_event(StreamEvent::Retry {
                        error: &error,
                        attempt,
                        max,
                        wait,
                    });
                    let since = std::time::Instant::now();
                    tokio::time::sleep(wait).await;
                    if let Some(a) = trace.attempts.last_mut() {
                        a.planned_backoff_ms = Some(trace::ms(wait));
                        a.backoff_ms = Some(trace::ms(since.elapsed()));
                    }
                }
                result => return result,
            }
        }
    }
}

/// The readable reasoning in a `thinking` or `openai_reasoning` block: the
/// reasoning itself if the provider gave it, else its summary. Never
/// signatures or encrypted data.
pub fn reasoning_text(block: &Value) -> String {
    if block["type"] == "thinking" {
        return block["thinking"].as_str().unwrap_or_default().to_owned();
    }
    let parts = |field: &str, kind: &str, separator: &str| {
        block["item"][field]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == kind)
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(separator)
    };
    let raw = parts("content", "reasoning_text", "");
    if raw.trim().is_empty() {
        parts("summary", "summary_text", "\n\n")
    } else {
        raw
    }
}

/// Whether `message` was produced by the model `spec`: model-bound blocks
/// in it may be sent back.
fn same_source(message: &Message, spec: &str) -> bool {
    message.source.as_deref() == Some(spec)
}

/// The names of the tools a tool result's `content` loads, in its
/// `tool_reference` blocks.
fn references(content: &Value) -> Vec<&str> {
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    blocks
        .iter()
        .filter(|b| b["type"] == "tool_reference")
        .filter_map(|b| b["tool_name"].as_str())
        .collect()
}

/// A tool result's `content` with no `tool_reference` blocks, for a
/// request that sends every tool in full: what they loaded, as text.
fn references_as_text(content: &Value) -> Value {
    let names = references(content);
    if names.is_empty() {
        return content.clone();
    }
    Value::String(format!(
        "Loaded {}; they can be called now.",
        names.join(", ")
    ))
}

/// Strictly parses streamed tool input. An empty input means no arguments.
fn parse_tool_input(raw: &str) -> Option<Value> {
    if raw.trim().is_empty() {
        return Some(serde_json::json!({}));
    }
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(Value::is_object)
}
