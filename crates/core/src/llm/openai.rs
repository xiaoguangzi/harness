//! OpenAI Responses API backend (`POST /v1/responses`, streaming,
//! stateless with `store: false`).
//!
//! The Anthropic-shaped history is converted to Responses input items:
//!
//! | history block                      | Responses input item                      |
//! |------------------------------------|-------------------------------------------|
//! | user `text` / `image` / `document` | user message: `input_text` / `input_image` / `input_file` |
//! | assistant `text`                   | assistant message with `output_text`      |
//! | assistant `tool_use`               | `function_call`                           |
//! | user `tool_result`                 | `function_call_output` (images and PDFs follow in a user message) |
//! | `openai_reasoning` (same model)    | the original `reasoning` item             |
//! | `thinking`                         | dropped (Anthropic-only)                  |
//!
//! Output items come back the other way: `message` text becomes `text`
//! blocks, `function_call` becomes `tool_use`, and a `reasoning` item that
//! carries `encrypted_content` is kept as an `openai_reasoning` block so it
//! can be replayed to the same model on the next request. Gateways to DeepSeek
//! give no encrypted copy: there the reasoning is kept, and replayed, as text
//! (see [`replayed_reasoning`]).

use anyhow::Result;
use serde_json::{Value, json};

use super::config::Target;
use super::{
    Message, Response, StreamEvent, ToolDef, Usage, http, parse_tool_input, references_as_text,
    same_source,
};

pub(super) async fn create(
    http_client: &reqwest::Client,
    target: &Target<'_>,
    system: &str,
    tools: &[ToolDef],
    messages: &[Message],
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
    trace: &mut super::trace::Trace,
) -> Result<Response> {
    let body = build_body(target, system, tools, messages);
    on_event(StreamEvent::RequestStart);
    let resp = http::post(
        http_client,
        &target.url("responses"),
        &target.headers(),
        &body,
        target.gzip(),
        target.provider,
        trace,
    )
    .await?;

    let on_event = &mut |event: StreamEvent<'_>| {
        trace.event(&event);
        on_event(event);
    };
    let mut acc = Accumulator {
        plain_reasoning: target.plain_reasoning(),
        ..Default::default()
    };
    http::read_sse(resp, "response.completed", on_event, |event, emit| {
        acc.apply(event, emit)
    })
    .await?;
    Ok(acc.finish())
}

fn build_body(target: &Target<'_>, system: &str, tools: &[ToolDef], messages: &[Message]) -> Value {
    let tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema,
                "strict": false,
            })
        })
        .collect();
    let sanitized;
    let messages = if target.multimodal() {
        messages
    } else {
        sanitized = messages
            .iter()
            .map(|m| Message {
                role: m.role,
                content: super::omit_media(&m.content),
                source: m.source.clone(),
                at: m.at,
            })
            .collect::<Vec<_>>();
        &sanitized
    };
    let mut body = json!({
        "model": target.model,
        "instructions": system,
        "input": to_input(messages, &target.spec()),
        "tools": tools,
        "parallel_tool_calls": true,
        "max_output_tokens": target.max_tokens(),
        "stream": true,
        // Stateless: the full history is sent every time, with reasoning
        // carried as encrypted items.
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "reasoning": {"effort": target.effort.as_str()},
    });
    if let Some(key) = target.prompt_cache_key() {
        body["prompt_cache_key"] = json!(key);
    }
    target.apply_extra_body(&mut body);
    body
}

/// Converts the history into Responses input items.
fn to_input(messages: &[Message], spec: &str) -> Vec<Value> {
    let mut input = Vec::new();
    for message in messages {
        match message.role {
            "assistant" => assistant_items(message, same_source(message, spec), &mut input),
            _ => user_items(message, &mut input),
        }
    }
    input
}

fn assistant_items(message: &Message, own: bool, input: &mut Vec<Value>) {
    let mut text = Vec::new();
    let flush = |text: &mut Vec<Value>, input: &mut Vec<Value>| {
        if !text.is_empty() {
            input.push(
                json!({"type": "message", "role": "assistant", "content": std::mem::take(text)}),
            );
        }
    };
    // The advisor's plain advice, from a Claude model's turn, as text.
    let blocks = super::advisor::for_other_model(message.content.clone());
    for block in &blocks {
        match block["type"].as_str().unwrap_or("") {
            "text" => text.push(json!({"type": "output_text", "text": block["text"]})),
            "tool_use" => {
                flush(&mut text, input);
                input.push(json!({
                    "type": "function_call",
                    "call_id": block["id"],
                    "name": block["name"],
                    "arguments": block["input"].to_string(),
                }));
            }
            "openai_reasoning" if own => {
                flush(&mut text, input);
                input.push(replayed_reasoning(&block["item"]));
            }
            _ => {} // thinking, fallback markers, other models' reasoning
        }
    }
    flush(&mut text, input);
}

/// A kept reasoning item as the request carries it. Plain reasoning goes in
/// `summary` too: some gateways read the text from there and silently drop
/// an item that only has `content`, others (vLLM) read `content` first.
fn replayed_reasoning(item: &Value) -> Value {
    let mut item = item.clone();
    let no_summary = item["summary"].as_array().is_none_or(Vec::is_empty);
    if no_summary && !item["encrypted_content"].is_string() && has_plain_reasoning(&item) {
        let text = super::reasoning_text(&json!({"item": &item}));
        item["summary"] = json!([{"type": "summary_text", "text": text}]);
    }
    item
}

fn user_items(message: &Message, input: &mut Vec<Value>) {
    let mut parts = Vec::new();
    let mut result_files = Vec::new();
    for block in &message.content {
        match block["type"].as_str().unwrap_or("") {
            "tool_result" => {
                // Every tool is sent in full: what `tool_search` loaded is text.
                let (text, images) = split_tool_result(&references_as_text(&block["content"]));
                let output = if block["is_error"] == true {
                    format!("Error: {text}")
                } else {
                    text
                };
                input.push(json!({"type": "function_call_output", "call_id": block["tool_use_id"], "output": output}));
                result_files.extend(images);
            }
            _ => parts.extend(user_part(block)),
        }
    }
    // Function call outputs are plain text for broad gateway support; any
    // images or PDFs a tool returned follow in a user message.
    if !result_files.is_empty() {
        let mut content =
            vec![json!({"type": "input_text", "text": "Files returned by the tool calls above:"})];
        content.extend(result_files);
        input.push(json!({"role": "user", "content": content}));
    }
    if !parts.is_empty() {
        input.push(json!({"role": "user", "content": parts}));
    }
}

fn user_part(block: &Value) -> Option<Value> {
    match block["type"].as_str().unwrap_or("") {
        "text" => Some(json!({"type": "input_text", "text": block["text"]})),
        "image" => image_part(block),
        "document" if block["source"]["type"] == "base64" => {
            let src = &block["source"];
            Some(json!({
                "type": "input_file",
                "filename": block["title"].as_str().unwrap_or("document.pdf"),
                "file_data": format!("data:{};base64,{}", src["media_type"].as_str().unwrap_or("application/pdf"), src["data"].as_str().unwrap_or("")),
            }))
        }
        _ => None,
    }
}

fn image_part(block: &Value) -> Option<Value> {
    let src = &block["source"];
    let url = match src["type"].as_str()? {
        "base64" => format!(
            "data:{};base64,{}",
            src["media_type"].as_str()?,
            src["data"].as_str()?
        ),
        "url" => src["url"].as_str()?.to_string(),
        _ => return None,
    };
    Some(json!({"type": "input_image", "image_url": url}))
}

/// Splits `tool_result` content (a string or a list of blocks) into text
/// and `input_image` / `input_file` parts.
fn split_tool_result(content: &Value) -> (String, Vec<Value>) {
    match content {
        Value::String(s) => (s.clone(), Vec::new()),
        Value::Array(blocks) => {
            let text: Vec<&str> = blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect();
            let images = blocks
                .iter()
                .filter(|b| b["type"] != "text")
                .filter_map(user_part)
                .collect();
            (text.join("\n"), images)
        }
        _ => (String::new(), Vec::new()),
    }
}

/// Collects output items from the event stream.
#[derive(Default)]
struct Accumulator {
    items: Vec<Value>,
    /// The final `response` object, from `response.completed` or
    /// `response.incomplete`.
    final_response: Option<Value>,
    /// Whether text has streamed since the last completed message item.
    text_open: bool,
    /// Whether reasoning without an encrypted copy is kept as text.
    plain_reasoning: bool,
    /// The reasoning streamed since the last completed reasoning item.
    streamed_reasoning: String,
}

impl Accumulator {
    /// Applies one event; returns true once the response is finished.
    fn apply(
        &mut self,
        event: &Value,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<bool> {
        match event["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => {
                let delta = event["delta"].as_str().unwrap_or("");
                if !delta.is_empty() {
                    self.text_open = true;
                    on_event(StreamEvent::TextDelta(delta));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let delta = event["delta"].as_str().unwrap_or("");
                if self.plain_reasoning {
                    self.streamed_reasoning.push_str(delta);
                }
                on_event(StreamEvent::ThinkingDelta(delta));
            }
            "response.function_call_arguments.delta" => {
                on_event(StreamEvent::ToolInputDelta(
                    event["delta"].as_str().unwrap_or(""),
                ));
            }
            "response.output_item.added" => {
                let item = &event["item"];
                match item["type"].as_str().unwrap_or("") {
                    "reasoning" => on_event(StreamEvent::ThinkingDelta("")),
                    "function_call" => on_event(StreamEvent::ToolInputStart(
                        item["name"].as_str().unwrap_or(""),
                    )),
                    _ => {}
                }
            }
            "response.output_item.done" => {
                let mut item = event["item"].clone();
                match item["type"].as_str().unwrap_or("") {
                    "message" => self.end_text(&item, on_event),
                    "reasoning" => {
                        let streamed = std::mem::take(&mut self.streamed_reasoning);
                        if self.plain_reasoning {
                            item = with_plain_reasoning(item, streamed);
                        }
                    }
                    _ => {}
                }
                self.items.push(item);
            }
            "response.completed" | "response.incomplete" => {
                let response = event["response"].clone();
                if std::mem::take(&mut self.text_open) {
                    on_event(StreamEvent::TextEnd);
                } else if self.items.is_empty() {
                    // Nothing streamed: show the text of the final output,
                    // which `finish` falls back to.
                    for item in response["output"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|i| i["type"] == "message")
                    {
                        self.end_text(item, on_event);
                    }
                }
                self.final_response = Some(response);
                return Ok(true);
            }
            "response.failed" => {
                let error = &event["response"]["error"];
                let kind = error["code"].as_str().unwrap_or("");
                return Err(http::stream_error(
                    format!("response failed: {error}"),
                    kind,
                ));
            }
            "error" => {
                let error = event.get("error").unwrap_or(event);
                let kind = ["type", "code"]
                    .iter()
                    .find_map(|k| error[k].as_str().filter(|&s| s != "error"));
                return Err(http::stream_error(
                    format!("API stream error: {error}"),
                    kind.unwrap_or(""),
                ));
            }
            _ => {}
        }
        Ok(false)
    }

    /// Ends a message's streamed text, or shows its text at once if none
    /// streamed (some gateways send only whole items).
    fn end_text(&mut self, message: &Value, on_event: &mut (dyn FnMut(StreamEvent) + Send)) {
        if !std::mem::take(&mut self.text_open) {
            let text = message_texts(message).concat();
            if text.is_empty() {
                return;
            }
            on_event(StreamEvent::TextDelta(&text));
        }
        on_event(StreamEvent::TextEnd);
    }

    fn finish(mut self) -> Response {
        let final_response = self.final_response.unwrap_or_default();
        // Gateways that skip `output_item.done` still send the full output
        // on completion.
        if self.items.is_empty()
            && let Some(output) = final_response["output"].as_array()
        {
            self.items = output.clone();
        }
        // Some gateways stream reasoning without ever completing its item, or
        // complete it only in the final output.
        if self.plain_reasoning {
            let streamed = std::mem::take(&mut self.streamed_reasoning);
            match self
                .items
                .iter_mut()
                .find(|item| item["type"] == "reasoning")
            {
                Some(item) => *item = with_plain_reasoning(item.take(), streamed),
                None if !streamed.trim().is_empty() => {
                    let item = json!({"type": "reasoning"});
                    self.items.insert(0, with_plain_reasoning(item, streamed));
                }
                None => {}
            }
        }

        let mut response = Response::default();
        let usage = &final_response["usage"];
        response.reasoning_tokens = super::trace::reasoning_tokens(usage);
        if usage.is_object() {
            // Some Responses gateways forward the underlying DeepSeek or
            // Chat Completions usage fields. Input already includes cache hits.
            let cached = usage["input_tokens_details"]["cached_tokens"]
                .as_u64()
                .or_else(|| usage["prompt_tokens_details"]["cached_tokens"].as_u64())
                .or_else(|| usage["prompt_cache_hit_tokens"].as_u64())
                .unwrap_or(0);
            let input = usage["input_tokens"]
                .as_u64()
                .or_else(|| usage["prompt_tokens"].as_u64())
                .unwrap_or_else(|| {
                    cached.saturating_add(usage["prompt_cache_miss_tokens"].as_u64().unwrap_or(0))
                });
            response.usage = Some(Usage {
                input_tokens: input,
                cache_read_tokens: cached,
                cache_write_tokens: 0,
                output_tokens: usage["output_tokens"]
                    .as_u64()
                    .or_else(|| usage["completion_tokens"].as_u64())
                    .unwrap_or(0),
            });
        }
        let mut has_calls = false;
        for item in &self.items {
            match item["type"].as_str().unwrap_or("") {
                "message" => {
                    for text in message_texts(item) {
                        response.content.push(json!({"type": "text", "text": text}));
                    }
                }
                "function_call" => {
                    has_calls = true;
                    let id = item["call_id"].as_str().unwrap_or("").to_string();
                    let raw = item["arguments"].as_str().unwrap_or("");
                    let input = parse_tool_input(raw).unwrap_or_else(|| {
                        response
                            .invalid_tool_inputs
                            .insert(id.clone(), raw.to_string());
                        json!({})
                    });
                    response.content.push(
                        json!({"type": "tool_use", "id": id, "name": item["name"], "input": input}),
                    );
                }
                "reasoning"
                    if item["encrypted_content"].is_string()
                        || (self.plain_reasoning && has_plain_reasoning(item)) =>
                {
                    response
                        .content
                        .push(json!({"type": "openai_reasoning", "item": item}));
                }
                _ => {}
            }
        }

        // Stateless Responses requests only replay the reasoning kept above.
        // Other reasoning was billed, but is absent from the next input. Keep
        // usage intact and exclude it only from the context estimate.
        if let Some(usage) = response.usage
            && let Some(reasoning) = response.reasoning_tokens
            && let Some(replayed) = usage.output_tokens.checked_sub(reasoning)
            && !response
                .content
                .iter()
                .any(|b| b["type"] == "openai_reasoning")
        {
            response.context_tokens = Some(usage.input_tokens.saturating_add(replayed));
        }

        let incomplete = final_response["incomplete_details"]["reason"].as_str();
        response.stop_reason = Some(
            match incomplete {
                Some("max_output_tokens") => "max_tokens",
                Some("content_filter") => "refusal",
                _ if has_calls => "tool_use",
                _ => "end_turn",
            }
            .to_string(),
        );
        if incomplete == Some("content_filter") {
            response.stop_details = Some(final_response["incomplete_details"].clone());
        }
        response
    }
}

/// A reasoning item in the form it is kept in when it has no encrypted copy:
/// its text once, as `reasoning_text`, taken from the item, or else from what
/// `streamed`.
fn with_plain_reasoning(item: Value, streamed: String) -> Value {
    if item["encrypted_content"].is_string() {
        return item;
    }
    let mut text = super::reasoning_text(&json!({"item": &item}));
    if text.trim().is_empty() {
        text = streamed;
    }
    if text.trim().is_empty() {
        return item;
    }
    let mut plain = json!({
        "type": "reasoning",
        "summary": [],
        "content": [{"type": "reasoning_text", "text": text}],
    });
    if item["id"].is_string() {
        plain["id"] = item["id"].clone();
    }
    plain
}

fn has_plain_reasoning(item: &Value) -> bool {
    item["content"].as_array().is_some_and(|parts| {
        parts.iter().any(|part| {
            part["type"] == "reasoning_text"
                && part["text"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
        })
    })
}

/// The text parts of a `message` output item.
fn message_texts(message: &Value) -> Vec<String> {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| match part["type"].as_str().unwrap_or("") {
            "output_text" => Some(part["text"].as_str().unwrap_or("").to_string()),
            "refusal" => Some(format!(
                "[refusal] {}",
                part["refusal"].as_str().unwrap_or("")
            )),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_replayed_reasoning_counts_towards_context() {
        let response = |items| {
            Accumulator {
                items,
                final_response: Some(json!({"usage": {
                    "input_tokens": 148479, "output_tokens": 12837,
                    "output_tokens_details": {"reasoning_tokens": 12550}
                }})),
                ..Default::default()
            }
            .finish()
        };
        let plain = response(vec![]);
        assert_eq!(plain.context(), Some(148_766));
        assert_eq!(plain.usage.unwrap().output_tokens, 12_837);
        let encrypted = response(vec![
            json!({"type":"reasoning", "encrypted_content":"opaque"}),
        ]);
        assert_eq!(encrypted.context(), Some(161_316));
    }

    #[test]
    fn plain_reasoning_is_kept_once_and_replayed_where_gateways_read_it() {
        let response = |plain_reasoning, item| {
            Accumulator {
                items: vec![item],
                plain_reasoning,
                streamed_reasoning: if plain_reasoning {
                    "the plan".into()
                } else {
                    String::new()
                },
                ..Default::default()
            }
            .finish()
        };
        let bare = json!({"type": "reasoning", "id": "rs_1", "summary": []});
        assert!(response(false, bare.clone()).content.is_empty());
        let kept = response(true, bare).content;
        assert_eq!(kept[0]["item"]["summary"], json!([]));
        assert_eq!(super::super::reasoning_text(&kept[0]), "the plan");

        let message = |source: &str| Message {
            role: "assistant",
            content: kept.clone(),
            source: Some(source.into()),
            at: None,
        };
        let sent = to_input(&[message("p/deepseek-x")], "p/deepseek-x");
        assert_eq!(
            sent[0]["summary"],
            json!([{"type": "summary_text", "text": "the plan"}])
        );
        assert_eq!(sent[0]["content"][0]["text"], "the plan");
        assert!(to_input(&[message("p/other")], "p/deepseek-x").is_empty());
    }
}
