//! OpenAI Chat Completions API backend (`POST /v1/chat/completions`,
//! streaming).
//!
//! The Anthropic-shaped history is converted to chat messages:
//!
//! | history block                      | chat message / content part               |
//! |------------------------------------|-------------------------------------------|
//! | user `text` / `image` / `document` | `text` / `image_url` / `file` parts       |
//! | assistant `text`                   | assistant `content`                       |
//! | assistant `tool_use`               | assistant `tool_calls`                    |
//! | user `tool_result`                 | `tool` message (images and PDFs follow in a user message) |
//! | `thinking` / `openai_reasoning`    | dropped (not replayed by this API)        |
//!
//! Output comes back the other way: `content` deltas become `text` blocks,
//! `reasoning_content` / `reasoning` deltas become `thinking` blocks, and
//! streamed `tool_calls` become `tool_use` blocks.

use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::{Value, json};

use super::config::Target;
use super::{
    Message, Response, StreamEvent, ToolDef, Usage, http, parse_tool_input, references_as_text,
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
        &target.url("chat/completions"),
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
    let mut acc = Accumulator::default();
    http::read_sse(resp, "[DONE]", on_event, |event, emit| {
        acc.apply(event, emit)
    })
    .await?;
    Ok(acc.finish())
}

fn build_body(target: &Target<'_>, system: &str, tools: &[ToolDef], messages: &[Message]) -> Value {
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
    let mut converted = Vec::new();
    if !system.trim().is_empty() {
        converted.push(json!({"role": "system", "content": system}));
    }
    converted.extend(to_messages(messages));
    let mut body = json!({
        "model": target.model,
        "messages": converted,
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_tokens": target.max_tokens(),
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                        }
                    })
                })
                .collect(),
        );
        body["parallel_tool_calls"] = json!(true);
    }
    // DeepSeek rejects parameters it does not know; `extra_body` can still
    // set it for gateways that expect it.
    if !super::config::is_deepseek(target.model) {
        body["reasoning_effort"] = json!(target.effort.as_str());
    }
    if let Some(key) = target.prompt_cache_key() {
        body["prompt_cache_key"] = json!(key);
    }
    target.apply_extra_body(&mut body);
    body
}

fn to_messages(messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    for message in messages {
        match message.role {
            "assistant" => assistant_message(message, &mut out),
            _ => user_message(message, &mut out),
        }
    }
    out
}

fn assistant_message(message: &Message, out: &mut Vec<Value>) {
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in super::advisor::for_other_model(message.content.clone()) {
        match block["type"].as_str().unwrap_or("") {
            "text" => text.push_str(block["text"].as_str().unwrap_or("")),
            "tool_use" => calls.push(json!({
                "id": block["id"],
                "type": "function",
                "function": {
                    "name": block["name"],
                    "arguments": block["input"].to_string(),
                }
            })),
            _ => {} // thinking, reasoning, other models' blocks
        }
    }
    if calls.is_empty() {
        if !text.is_empty() {
            out.push(json!({"role": "assistant", "content": text}));
        }
        return;
    }
    out.push(json!({
        "role": "assistant",
        "content": if text.is_empty() { Value::Null } else { json!(text) },
        "tool_calls": calls,
    }));
}

fn user_message(message: &Message, out: &mut Vec<Value>) {
    let mut parts = Vec::new();
    let mut result_files = Vec::new();
    for block in &message.content {
        match block["type"].as_str().unwrap_or("") {
            "tool_result" => {
                let (text, files) = split_tool_result(&references_as_text(&block["content"]));
                let content = if block["is_error"] == true {
                    format!("Error: {text}")
                } else {
                    text
                };
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": block["tool_use_id"],
                    "content": content,
                }));
                result_files.extend(files);
            }
            _ => parts.extend(user_part(block)),
        }
    }
    // Tool messages are plain text; any images or PDFs a tool returned
    // follow in a user message.
    if !result_files.is_empty() {
        let mut content =
            vec![json!({"type": "text", "text": "Files returned by the tool calls above:"})];
        content.extend(result_files);
        out.push(json!({"role": "user", "content": content}));
    }
    if parts.is_empty() {
        return;
    }
    if parts.iter().all(|part| part["type"] == "text") {
        let text = parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        out.push(json!({"role": "user", "content": text}));
    } else {
        out.push(json!({"role": "user", "content": parts}));
    }
}

fn user_part(block: &Value) -> Option<Value> {
    match block["type"].as_str().unwrap_or("") {
        "text" => Some(json!({"type": "text", "text": block["text"]})),
        "image" => image_part(block),
        "document" if block["source"]["type"] == "base64" => {
            let src = &block["source"];
            Some(json!({
                "type": "file",
                "file": {
                    "filename": block["title"].as_str().unwrap_or("document.pdf"),
                    "file_data": format!(
                        "data:{};base64,{}",
                        src["media_type"].as_str().unwrap_or("application/pdf"),
                        src["data"].as_str().unwrap_or("")
                    ),
                }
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
    Some(json!({"type": "image_url", "image_url": {"url": url}}))
}

/// Splits `tool_result` content (a string or a list of blocks) into text
/// and `image_url` / `file` parts.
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

/// A streamed tool call, assembled from its deltas.
#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
    started: bool,
}

/// Collects output from the Chat Completions event stream.
#[derive(Default)]
struct Accumulator {
    text: String,
    reasoning: String,
    calls: BTreeMap<u64, Call>,
    usage: Option<Value>,
    finish_reason: Option<String>,
    text_open: bool,
    finished: bool,
}

impl Accumulator {
    /// Applies one chunk; returns true once the stream is done.
    fn apply(
        &mut self,
        event: &Value,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<bool> {
        if let Some(error) = event.get("error").filter(|e| !e.is_null()) {
            let kind = ["type", "code"]
                .iter()
                .find_map(|k| error[*k].as_str().filter(|&s| s != "error"));
            return Err(http::stream_error(
                format!("API stream error: {error}"),
                kind.unwrap_or(""),
            ));
        }
        if let Some(usage) = event.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(usage.clone());
        }
        if let Some(choices) = event["choices"].as_array() {
            for choice in choices {
                self.apply_choice(choice, on_event);
            }
        }
        Ok(self.finished && self.usage.is_some())
    }

    fn apply_choice(&mut self, choice: &Value, on_event: &mut (dyn FnMut(StreamEvent) + Send)) {
        let delta = &choice["delta"];
        if let Some(reasoning) = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
            && !reasoning.is_empty()
        {
            self.reasoning.push_str(reasoning);
            on_event(StreamEvent::ThinkingDelta(reasoning));
        }
        if let Some(text) = delta["content"].as_str()
            && !text.is_empty()
        {
            self.text.push_str(text);
            self.text_open = true;
            on_event(StreamEvent::TextDelta(text));
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let index = call["index"].as_u64().unwrap_or(0);
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = call["id"].as_str().filter(|s| !s.is_empty()) {
                    entry.id = id.to_string();
                }
                if let Some(name) = call["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                    entry.name = name.to_string();
                }
                if !entry.started && !entry.name.is_empty() {
                    entry.started = true;
                    on_event(StreamEvent::ToolInputStart(&entry.name));
                }
                if let Some(args) = call["function"]["arguments"].as_str()
                    && !args.is_empty()
                {
                    entry.arguments.push_str(args);
                    on_event(StreamEvent::ToolInputDelta(args));
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str().filter(|r| !r.is_empty()) {
            self.finish_reason = Some(reason.to_string());
            self.finished = true;
            if std::mem::take(&mut self.text_open) {
                on_event(StreamEvent::TextEnd);
            }
        }
    }

    fn finish(self) -> Response {
        let mut response = Response::default();
        if let Some(usage) = self.usage.filter(|u| u.is_object()) {
            let cached = usage["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .or_else(|| usage["prompt_cache_hit_tokens"].as_u64())
                .unwrap_or(0);
            response.usage = Some(Usage {
                input_tokens: usage["prompt_tokens"].as_u64().unwrap_or(0),
                cache_read_tokens: cached,
                cache_write_tokens: 0,
                output_tokens: usage["completion_tokens"].as_u64().unwrap_or(0),
            });
            response.reasoning_tokens = usage["completion_tokens_details"]["reasoning_tokens"]
                .as_u64()
                .or_else(|| usage["reasoning_tokens"].as_u64());
        }
        if !self.reasoning.trim().is_empty() {
            response
                .content
                .push(json!({"type": "thinking", "thinking": self.reasoning}));
        }
        if !self.text.is_empty() {
            response
                .content
                .push(json!({"type": "text", "text": self.text}));
        }
        let mut has_calls = false;
        for (_, call) in self.calls {
            has_calls = true;
            let id = call.id;
            let input = parse_tool_input(&call.arguments).unwrap_or_else(|| {
                response
                    .invalid_tool_inputs
                    .insert(id.clone(), call.arguments.clone());
                json!({})
            });
            response
                .content
                .push(json!({"type": "tool_use", "id": id, "name": call.name, "input": input}));
        }
        response.stop_reason = Some(
            match self.finish_reason.as_deref() {
                Some("length") => "max_tokens",
                Some("content_filter") => "refusal",
                _ if has_calls => "tool_use",
                _ => "end_turn",
            }
            .to_string(),
        );
        // Reasoning is not replayed on later requests, so exclude it from
        // the context estimate while keeping the billed usage intact.
        if let Some(usage) = response.usage
            && let Some(reasoning) = response.reasoning_tokens
            && let Some(replayed) = usage.output_tokens.checked_sub(reasoning)
        {
            response.context_tokens = Some(usage.input_tokens.saturating_add(replayed));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(blocks: Vec<Value>) -> Message {
        Message {
            role: "user",
            content: blocks,
            source: None,
            at: None,
        }
    }

    #[test]
    fn converts_history_to_chat_messages() {
        let messages = vec![
            user(vec![json!({"type": "text", "text": "hi"})]),
            Message {
                role: "assistant",
                content: vec![
                    json!({"type": "thinking", "thinking": "hidden"}),
                    json!({"type": "text", "text": "checking"}),
                    json!({"type": "tool_use", "id": "call_1", "name": "read", "input": {"path": "a"}}),
                ],
                source: Some("p/m".into()),
                at: None,
            },
            user(vec![
                json!({"type": "tool_result", "tool_use_id": "call_1", "content": "ok"}),
                json!({"type": "text", "text": "thanks"}),
            ]),
        ];
        let sent = to_messages(&messages);
        assert_eq!(sent[0], json!({"role": "user", "content": "hi"}));
        assert_eq!(sent[1]["role"], "assistant");
        assert_eq!(sent[1]["content"], "checking");
        assert_eq!(sent[1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            sent[1]["tool_calls"][0]["function"]["arguments"],
            json!({"path": "a"}).to_string()
        );
        assert_eq!(
            sent[2],
            json!({"role": "tool", "tool_call_id": "call_1", "content": "ok"})
        );
        assert_eq!(sent[3], json!({"role": "user", "content": "thanks"}));
    }

    #[test]
    fn assembles_streamed_text_reasoning_and_tool_calls() {
        let mut acc = Accumulator::default();
        let mut events = Vec::new();
        let mut emit = |event: StreamEvent<'_>| {
            if let StreamEvent::TextDelta(t) = event {
                events.push(t.to_string());
            }
        };
        let chunks = [
            json!({"choices": [{"delta": {"reasoning_content": "plan"}}]}),
            json!({"choices": [{"delta": {"content": "hi "}}]}),
            json!({"choices": [{"delta": {"content": "there"}}]}),
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_1", "function": {"name": "read", "arguments": "{\"path\":"}}
            ]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"arguments": "\"a\"}"}}
            ]}, "finish_reason": "tool_calls"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 7,
                "completion_tokens_details": {"reasoning_tokens": 2}}}),
        ];
        for chunk in &chunks {
            let _ = acc.apply(chunk, &mut emit).unwrap();
        }
        let response = acc.finish();
        assert_eq!(events, vec!["hi ", "there"]);
        assert_eq!(response.content[0]["type"], "thinking");
        assert_eq!(response.content[0]["thinking"], "plan");
        assert_eq!(response.content[1]["text"], "hi there");
        assert_eq!(response.content[2]["type"], "tool_use");
        assert_eq!(response.content[2]["input"], json!({"path": "a"}));
        assert_eq!(response.stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(response.usage.unwrap().input_tokens, 10);
        assert_eq!(response.context(), Some(15));
    }
}
