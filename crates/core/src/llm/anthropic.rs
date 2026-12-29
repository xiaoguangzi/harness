//! Anthropic Messages API backend (`POST /v1/messages`, streaming).
//!
//! Content blocks pass through as raw JSON, so assistant turns (including
//! `thinking` blocks) are echoed back to the API unchanged.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::config::{CacheTtl, Target};
use super::{
    Message, Response, StreamEvent, ToolDef, Usage, advisor, http, parse_tool_input, references,
    references_as_text, same_source,
};

pub(super) const API_VERSION: &str = "2023-06-01";
/// The server-side tool search tool, which earlier versions used: its
/// calls in saved conversations are left out.
const SERVER_TOOL_SEARCH: &str = "tool_search_tool_bm25";
/// Models, as (base URL, model), whose requests failed with deferred tools
/// and went through with every tool in full: one model of a gateway may
/// take them where another does not.
static NO_TOOL_SEARCH: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());
/// Server-side refusal fallback, `fallbacks: "default"` form.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// Advisors the API refused for a model, as (base URL, model, advisor):
/// requests to it go on without them.
static NO_ADVISOR: Mutex<BTreeSet<(String, String, String)>> = Mutex::new(BTreeSet::new());

/// Whether the API refused `advisor` as the advisor of `target`'s model.
pub(super) fn advisor_refused(target: &Target<'_>, advisor: &str) -> bool {
    let key = (
        target.config.base_url.clone(),
        target.model.to_string(),
        advisor.to_string(),
    );
    NO_ADVISOR.lock().unwrap().contains(&key)
}

/// Whether `error` is the API refusing the advisor tool: the pairing, or a
/// gateway that does not know the tool.
fn refuses_advisor(error: &anyhow::Error) -> bool {
    matches!(http::status(error), Some(400 | 422))
        && error.to_string().to_ascii_lowercase().contains("advisor")
}

pub(super) async fn create(
    http_client: &reqwest::Client,
    target: &Target<'_>,
    system: &str,
    tools: &[ToolDef],
    messages: &[Message],
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
    trace: &mut super::trace::Trace,
) -> Result<Response> {
    let mut target = *target;
    let mut defer = defers(&target) && tools.iter().any(|t| t.defer_loading);
    let mut deferring_refused = false;
    let mut refused_advisor = None;
    let url = target.url("messages");
    let resp = loop {
        let body = build_body(&target, system, tools, messages, defer);
        let headers = request_headers(&target, &body);
        on_event(StreamEvent::RequestStart);
        match http::post(
            http_client,
            &url,
            &headers,
            &body,
            target.gzip(),
            target.provider,
            trace,
        )
        .await
        {
            // The API refused the advisor: without it, now and, if that
            // works, from now on for this model.
            Err(e) if target.advisor.is_some() && refuses_advisor(&e) => {
                let advisor = target.advisor.take().unwrap_or_default();
                refused_advisor = Some((
                    target.config.base_url.clone(),
                    target.model.to_string(),
                    advisor.to_string(),
                ));
                on_event(StreamEvent::AdvisorRefused(&super::retry_reason(&e)));
            }
            // Perhaps the model cannot defer tools: every tool in full then,
            // and so from now on with this provider if that works.
            Err(e) if defer && matches!(http::status(&e), Some(400 | 422)) => {
                (defer, deferring_refused) = (false, true);
            }
            Err(e) => return Err(e),
            Ok(resp) => break resp,
        }
    };
    if let Some(key) = refused_advisor {
        NO_ADVISOR.lock().unwrap().insert(key);
    }
    if deferring_refused {
        NO_TOOL_SEARCH
            .lock()
            .unwrap()
            .insert((target.config.base_url.clone(), target.model.to_string()));
    }

    let on_event = &mut |event: StreamEvent<'_>| {
        trace.event(&event);
        on_event(event);
    };
    let mut acc = Accumulator {
        provider: target.provider.to_string(),
        advisor: target.advisor.map(String::from),
        ..Default::default()
    };
    let result = http::read_sse(resp, "message_stop", on_event, |event, emit| {
        acc.apply(event, emit)
    })
    .await;
    if result.is_err() {
        // The request still used tokens: report what message_start told us.
        if let Some(usage) = acc.response.usage.filter(|u| u.input_tokens > 0) {
            on_event(StreamEvent::PartialUsage(usage));
        }
        result?;
    }
    let mut response = acc.finish();
    response.content = content_for_history(&response.content);
    Ok(response)
}

/// The headers of a request with `body`: the betas it needs among them.
fn request_headers(target: &Target<'_>, body: &Value) -> Vec<(String, String)> {
    let mut headers = target.headers();
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("anthropic-version"))
    {
        headers.push(("anthropic-version".into(), API_VERSION.into()));
    }
    let mut betas = Vec::new();
    if target.fallbacks() {
        betas.push(FALLBACK_BETA);
    }
    // Also for a history with the advisor's blocks in it, when the tool is
    // not sent.
    let advised = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["content"].as_array().into_iter().flatten());
    if target.advisor.is_some()
        || advised
            .clone()
            .any(|b| advisor::is_call(b) || advisor::is_result(b))
    {
        betas.push(advisor::BETA);
    }
    if !betas.is_empty()
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("anthropic-beta"))
    {
        headers.push(("anthropic-beta".into(), betas.join(",")));
    }
    headers
}

/// Whether requests to `target` may defer tools, for the model to load
/// with `tool_search`: when the provider has `tool_search` on and has not
/// refused it.
pub(super) fn defers(target: &Target<'_>) -> bool {
    target.tool_search()
        && !NO_TOOL_SEARCH
            .lock()
            .unwrap()
            .contains(&(target.config.base_url.clone(), target.model.to_string()))
}

/// The request body. With `defer`, the tools marked so are sent with
/// `defer_loading`; without it, every tool goes in full and what
/// `tool_search` loaded is told as text.
fn build_body(
    target: &Target<'_>,
    system: &str,
    tools: &[ToolDef],
    messages: &[Message],
    defer: bool,
) -> Value {
    let spec = target.spec();
    let eager = target.eager_input_streaming();
    let names: HashSet<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let mut tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            let mut def = json!({"name": t.name, "description": t.description, "input_schema": t.input_schema});
            if eager && t.eager_input_streaming {
                def["eager_input_streaming"] = json!(true);
            }
            if defer && t.defer_loading {
                def["defer_loading"] = json!(true);
            }
            def
        })
        .collect();
    if let Some(model) = target.advisor {
        tools.push(advisor::tool(model));
    }
    let media_inside = target.tool_result_media();
    let multimodal = target.multimodal();
    let messages: Vec<Value> = messages
        .iter()
        .filter_map(|m| {
            let mut content = history_blocks(m, &spec);
            if !multimodal {
                content = super::omit_media(&content);
            }
            for block in content.iter_mut().filter(|b| b["type"] == "tool_result") {
                block["content"] = tool_references(&block["content"], defer.then_some(&names));
            }
            if !media_inside {
                content = lift_tool_media(content);
            }
            (!content.is_empty()).then(|| {
                let mut message = json!({"role": m.role, "content": null});
                message["content"] = Value::Array(content);
                message
            })
        })
        .collect();

    let cache = target.cache_ttl().map(|ttl| match ttl {
        CacheTtl::FiveMinutes => json!({"type": "ephemeral"}),
        CacheTtl::OneHour => json!({"type": "ephemeral", "ttl": "1h"}),
    });
    let mut body = json!({
        "model": target.model,
        "max_tokens": target.max_tokens(),
        "system": system_prompt(system, cache.as_ref()),
        "tools": null,
        "messages": null,
        "stream": true,
    });
    // Move the already normalized trees instead of cloning the full history
    // (including base64 media) through serde_json's macro a second time.
    body["tools"] = Value::Array(tools);
    body["messages"] = Value::Array(messages);
    if target.thinking() {
        body["thinking"] = json!({"type": "adaptive"});
        body["output_config"] = json!({"effort": target.effort.as_str()});
    }
    if let Some(cache) = cache {
        // Automatic prompt caching: the growing conversation prefix is
        // re-read from cache on every loop iteration.
        body["cache_control"] = cache;
    }
    if target.fallbacks() {
        // On a safety decline, the API re-runs the request on a fallback
        // model chosen by refusal category.
        body["fallbacks"] = json!("default");
    }
    target.apply_extra_body(&mut body);
    body
}

/// The system prompt as the request takes it. With caching (`cache`, the
/// `cache_control` of the request) it is a block with a breakpoint of its
/// own, of the same lifetime: the automatic breakpoint only ever sits at
/// the end of the conversation, so without this one the tools and the
/// system prompt are written again whenever the messages before it change
/// (a compaction, `/rewind`, `/clear`, a new session in the same project)
/// and for every subagent of a kind, whose first messages differ.
fn system_prompt(system: &str, cache: Option<&Value>) -> Value {
    match cache {
        // The API refuses an empty text block.
        Some(cache) if !system.is_empty() => {
            json!([{"type": "text", "text": system, "cache_control": cache}])
        }
        _ => json!(system),
    }
}

/// A message's blocks as sent to `spec`: OpenAI reasoning items never go to
/// Anthropic, thinking blocks and the advisor's only go back to the model
/// that wrote them (plain advice as text to others), and server-side tool
/// searches, from earlier versions, not at all.
fn history_blocks(message: &Message, spec: &str) -> Vec<Value> {
    let own = same_source(message, spec);
    let blocks: Vec<Value> = message
        .content
        .iter()
        .filter(|b| match b["type"].as_str().unwrap_or("") {
            "openai_reasoning" => false,
            "thinking" | "redacted_thinking" => own,
            "server_tool_use" if b["name"] == SERVER_TOOL_SEARCH => false,
            "tool_search_tool_result" => false,
            _ => true,
        })
        .cloned()
        .collect();
    if own || message.role != "assistant" {
        blocks
    } else {
        advisor::for_other_model(blocks)
    }
}

/// A tool result's `content` with its `tool_reference` blocks as the
/// request takes them: as they are if it defers tools and has the tool
/// (`names`), otherwise as text. The API refuses a reference to a tool it
/// was not sent, such as one of an MCP server that is gone.
fn tool_references(content: &Value, names: Option<&HashSet<&str>>) -> Value {
    let Some(names) = names else {
        return references_as_text(content);
    };
    let missing: Vec<&str> = references(content)
        .into_iter()
        .filter(|n| !names.contains(n))
        .collect();
    if missing.is_empty() {
        return content.clone();
    }
    let kept: Vec<Value> = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| {
            b["type"] != "tool_reference"
                || b["tool_name"].as_str().is_some_and(|n| names.contains(n))
        })
        .cloned()
        .collect();
    if kept.is_empty() {
        return Value::String(format!(
            "Loaded {}, which are no longer available.",
            missing.join(", ")
        ));
    }
    Value::Array(kept)
}

/// Moves the images and PDFs out of a user message's tool results, to
/// follow the last result as blocks of their own: many gateways drop them
/// from tool results but pass them in a user message.
fn lift_tool_media(blocks: Vec<Value>) -> Vec<Value> {
    let mut lifted = Vec::new();
    let mut blocks: Vec<Value> = blocks
        .into_iter()
        .map(|mut block| {
            if block["type"] == "tool_result"
                && let Some(items) = block["content"].as_array()
                && items.iter().any(is_media)
            {
                let (media, mut text): (Vec<Value>, Vec<Value>) = items.iter().cloned().partition(is_media);
                text.push(json!({"type": "text", "text": "(The image or PDF itself follows the tool results.)"}));
                lifted.extend(media);
                block["content"] = Value::Array(text);
            }
            block
        })
        .collect();
    if !lifted.is_empty() {
        let at = blocks
            .iter()
            .rposition(|b| b["type"] == "tool_result")
            .map_or(0, |i| i + 1);
        let mut follow =
            vec![json!({"type": "text", "text": "Files returned by the tool calls above:"})];
        follow.extend(lifted);
        blocks.splice(at..at, follow);
    }
    blocks
}

fn is_media(block: &Value) -> bool {
    matches!(block["type"].as_str(), Some("image" | "document"))
}

/// Folds stream events into complete content blocks.
#[derive(Default)]
struct Accumulator {
    response: Response,
    /// Block index -> accumulated `input_json_delta` fragments.
    partial_json: HashMap<usize, String>,
    /// Whether text has streamed since the last `TextEnd`. Consecutive text
    /// blocks (split by citations, or by gateways that open a block per
    /// chunk) are one run of text, ended by a tool call or the message end.
    text_open: bool,
    /// The provider, for the advisor's usage, and the advisor the request
    /// carries.
    provider: String,
    advisor: Option<String>,
}

impl Accumulator {
    /// Applies one event; returns true on `message_stop`.
    fn apply(
        &mut self,
        event: &Value,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<bool> {
        let content = &mut self.response.content;
        match event["type"].as_str().unwrap_or("") {
            "content_block_start" => {
                let index = event["index"].as_u64().unwrap_or(content.len() as u64) as usize;
                if content.len() <= index {
                    content.resize(index + 1, Value::Null);
                }
                content[index] = event["content_block"].clone();
                let kind = content[index]["type"].as_str().unwrap_or("");
                if !matches!(kind, "text" | "thinking" | "redacted_thinking")
                    && std::mem::take(&mut self.text_open)
                {
                    on_event(StreamEvent::TextEnd);
                }
                match kind {
                    "thinking" => on_event(StreamEvent::ThinkingDelta(
                        content[index]["thinking"].as_str().unwrap_or(""),
                    )),
                    "redacted_thinking" => on_event(StreamEvent::ThinkingDelta("")),
                    "tool_use" => on_event(StreamEvent::ToolInputStart(
                        content[index]["name"].as_str().unwrap_or(""),
                    )),
                    _ if advisor::is_call(&content[index]) => {
                        on_event(StreamEvent::AdvisorStart(
                            self.advisor.as_deref().unwrap_or(advisor::TOOL_NAME),
                        ));
                    }
                    // It comes whole, with no deltas.
                    _ if advisor::is_result(&content[index]) => {
                        on_event(StreamEvent::AdvisorResult(advisor::Outcome::of(
                            &content[index],
                        )));
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = event["index"].as_u64().unwrap_or(0) as usize;
                let delta = &event["delta"];
                let Some(block) = content.get_mut(index) else {
                    bail!("delta for unknown content block {index}");
                };
                match delta["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        let text = delta["text"].as_str().unwrap_or("");
                        append_str(block, "text", text);
                        self.text_open = true;
                        on_event(StreamEvent::TextDelta(text));
                    }
                    "thinking_delta" if block["type"] == "thinking" => {
                        let thinking = delta["thinking"].as_str().unwrap_or("");
                        append_str(block, "thinking", thinking);
                        on_event(StreamEvent::ThinkingDelta(thinking));
                    }
                    "signature_delta" => block["signature"] = delta["signature"].clone(),
                    "input_json_delta" => {
                        let json = delta["partial_json"].as_str().unwrap_or("");
                        self.partial_json.entry(index).or_default().push_str(json);
                        on_event(StreamEvent::ToolInputDelta(json));
                    }
                    "citations_delta" => match block["citations"].as_array_mut() {
                        Some(list) => list.push(delta["citation"].clone()),
                        None => block["citations"] = json!([delta["citation"]]),
                    },
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = event["index"].as_u64().unwrap_or(0) as usize;
                let Some(block) = content.get_mut(index) else {
                    bail!("stop for unknown content block {index}");
                };
                if block["type"] == "server_tool_use" {
                    // A server tool's input, which the API has run already.
                    if let Some(input) = self
                        .partial_json
                        .remove(&index)
                        .as_deref()
                        .and_then(parse_tool_input)
                    {
                        block["input"] = input;
                    }
                } else if block["type"] == "tool_use" {
                    let raw = self.partial_json.remove(&index).unwrap_or_default();
                    match parse_tool_input(&raw) {
                        Some(input) => block["input"] = input,
                        None => {
                            block["input"] = json!({});
                            let id = block["id"].as_str().unwrap_or("").to_string();
                            self.response.invalid_tool_inputs.insert(id, raw);
                        }
                    }
                }
            }
            // Usage comes at message_start and, cumulatively, at
            // message_delta; some gateways only fill in the latter.
            "message_start" => self.apply_usage(&event["message"]["usage"]),
            "message_delta" => {
                self.apply_usage(&event["usage"]);
                let delta = &event["delta"];
                if let Some(reason) = delta["stop_reason"].as_str() {
                    self.response.stop_reason = Some(reason.to_string());
                }
                if !delta["stop_details"].is_null() {
                    self.response.stop_details = Some(delta["stop_details"].clone());
                }
            }
            "message_stop" => {
                if std::mem::take(&mut self.text_open) {
                    on_event(StreamEvent::TextEnd);
                }
                return Ok(true);
            }
            "error" => {
                let error = &event["error"];
                let kind = error["type"].as_str().unwrap_or("");
                return Err(http::stream_error(
                    format!("API stream error: {error}"),
                    kind,
                ));
            }
            _ => {} // ping, and future event types
        }
        Ok(false)
    }

    fn apply_usage(&mut self, usage: &Value) {
        if !usage.is_object() {
            return;
        }
        let input: Vec<u64> = [
            "input_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        ]
        .iter()
        .filter_map(|k| usage[k].as_u64())
        .collect();
        if let Some(count) = super::trace::reasoning_tokens(usage) {
            self.response.reasoning_tokens = Some(count);
        }
        let total = self.response.usage.get_or_insert_default();
        if input.iter().sum::<u64>() > 0 {
            total.input_tokens = input.iter().sum();
            total.cache_write_tokens = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
            total.cache_read_tokens = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
        }
        if let Some(output) = usage["output_tokens"].as_u64() {
            total.output_tokens = output;
        }
        // With the advisor, a response is several requests: the model's
        // (`message`), which the totals add up, and the advisor's, which
        // they leave out.
        if let Some(iterations) = usage["iterations"].as_array() {
            let tokens = |i: &Value| Usage {
                input_tokens: [
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ]
                .iter()
                .filter_map(|k| i[k].as_u64())
                .sum(),
                cache_read_tokens: i["cache_read_input_tokens"].as_u64().unwrap_or(0),
                cache_write_tokens: i["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                output_tokens: i["output_tokens"].as_u64().unwrap_or(0),
            };
            let last = iterations
                .iter()
                .rfind(|i| i["type"] == "message")
                .map(tokens);
            self.response.context_tokens = last.map(|u| u.input_tokens + u.output_tokens);
            self.response.advisor_usage = iterations
                .iter()
                .filter(|i| i["type"] == "advisor_message")
                .map(|i| {
                    (
                        format!(
                            "{}/{}",
                            self.provider,
                            i["model"].as_str().unwrap_or(advisor::TOOL_NAME)
                        ),
                        tokens(i),
                    )
                })
                .collect();
        }
    }

    fn finish(mut self) -> Response {
        self.response.content.retain(|b| !b.is_null());
        self.response
    }
}

fn append_str(block: &mut Value, field: &str, text: &str) {
    let current = block[field].as_str().unwrap_or("");
    block[field] = Value::String(format!("{current}{text}"));
}

/// Prepares response content to be echoed back as the assistant turn.
///
/// After a mid-output refusal fallback, blocks before the last `fallback`
/// marker belong to the declined attempt: only its `text` blocks may be sent
/// back. Everything after the marker (and every block when there is no
/// marker) is kept unchanged.
fn content_for_history(content: &[Value]) -> Vec<Value> {
    let boundary = content.iter().rposition(|b| b["type"] == "fallback");
    match boundary {
        None => content.to_vec(),
        Some(i) => content[..i]
            .iter()
            .filter(|b| b["type"] == "text")
            .chain(&content[i + 1..])
            .cloned()
            .collect(),
    }
}
