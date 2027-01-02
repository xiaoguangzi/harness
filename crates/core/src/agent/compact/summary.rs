//! The request that has the model summarize the conversation.
//!
//! It reuses the main request up to the cut, then adds one message: same system
//! prompt, tools, effort and history, so the provider reads all but the
//! instruction from its cache.

use std::time::Instant;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::super::fold::{output_name, output_text};
use super::super::{Agent, Observer, RequestPrefix, RequestTiming};
use super::{Compaction, MARGIN_PERCENT, has_tool_results, size};
use crate::llm::{Message, StreamEvent, Usage};

const PROMPT: &str = "CONTEXT CHECKPOINT. The conversation above is about to be replaced by a summary that you write \
now. Whoever continues has only that summary, the user's recent messages word for word and \
some recently read files, all added for you. Don't call tools, don't continue the task, and reply with the summary \
only, in the language the user writes in.

Cover, leaving out what does not apply:
1. Goal: what the user wants now, with their constraints, corrections and preferences that still hold.
2. State: what is done, what is half done, and the exact next step.
3. Decisions: what was chosen and why, and what was tried and failed, so it is not tried again.
4. Evidence: checks that actually ran and their results, and errors still open. Say what was not verified.
5. References: paths, identifiers, commands, URLs and values needed to go on, copied exactly.

If the conversation starts with an earlier summary, carry over what still holds and drop what is done or superseded. \
State only what the conversation shows. Leave out exploration logs, long quotes and file listings. Be brief for a \
short conversation, and stay under about 2,000 tokens for a long one.";

/// Added to the instruction when the first reply could not be used.
const REWRITE: &str = "An earlier attempt at this summary could not be used";

/// Adds an instruction as a message of its own, even after a user message:
/// growing the last message instead would change what the cache ends with.
pub(in super::super) fn with_instruction(history: &[Message], text: String) -> Vec<Message> {
    let mut request = history.to_vec();
    request.push(Message::user(vec![json!({"type": "text", "text": text})]));
    request
}

impl Agent {
    /// Asks the model to summarize the planned prefix, with what the user asked it
    /// to `focus` on. A reply that is no summary is asked for once more; a
    /// request too long even for that leaves out the oldest part. The
    /// summary is not shown as it streams.
    pub(super) async fn summarize(
        &self,
        plan: super::plan::Plan,
        focus: Option<&str>,
        auxiliary: &RequestPrefix,
        observer: &mut dyn Observer,
        report: &mut Compaction,
    ) -> Result<String> {
        let mut prompt = PROMPT.to_string();
        if plan.cut < plan.end {
            prompt.push_str("\nThis is an earlier prefix only. Later messages will follow verbatim. Record state at the cut, including exact file ranges, decisions and failed attempts. Do not speculate about later progress.");
        }
        if let Some(focus) = focus.map(str::trim).filter(|f| !f.is_empty()) {
            prompt.push_str(&format!(
                "\n\nThe user asked the summary to focus on: {focus}"
            ));
        }
        let mut request = with_instruction(&self.messages[..plan.cut], prompt);
        let mut rewritten = false;
        loop {
            match self
                .summary_request(&request, auxiliary, observer, report)
                .await
            {
                Ok(Reply::Summary(summary)) => return Ok(summary),
                Ok(Reply::Unusable(why)) if !rewritten => {
                    rewritten = true;
                    let note = format!(
                        "{REWRITE}: {why}. Write it now as plain text, in under 1,000 tokens."
                    );
                    if let Some(last) = request.last_mut() {
                        last.content.push(json!({"type": "text", "text": note}));
                    }
                }
                Ok(Reply::Unusable(why)) => bail!("compacting the conversation: {why}"),
                Err(e)
                    if is_context_overflow(&e)
                        && shrink_on_overflow(&mut request, report.overflow_retries) =>
                {
                    report.overflow_retries += 1;
                }
                Err(e) => return Err(e.context("compacting the conversation")),
            }
        }
    }

    async fn summary_request(
        &self,
        request: &[Message],
        auxiliary: &RequestPrefix,
        observer: &mut dyn Observer,
        report: &mut Compaction,
    ) -> Result<Reply> {
        let (log, model) = (&self.usage, self.client.spec());
        let system = &auxiliary.system;
        let tools = &auxiliary.tools;
        let request_no = self.begin_request();
        let started = Instant::now();
        let at = crate::protocol::unix_now();
        let mut trace = crate::llm::trace::Trace::new(started);
        let mut first_bytes: Option<Instant> = None;
        let mut partial_usage: Option<Usage> = None;
        let mut on_event = |event: StreamEvent| match event {
            StreamEvent::RequestStart => {
                first_bytes = None;
                observer.on_request_start_at(crate::protocol::unix_now());
            }
            StreamEvent::ResponseBytes(bytes) => {
                if bytes > 0 && first_bytes.is_none() {
                    first_bytes = Some(Instant::now());
                    observer.on_response_start();
                }
                observer.on_response_bytes(bytes);
            }
            StreamEvent::Retry {
                error,
                attempt,
                max,
                wait,
            } => observer.on_retry_at(error, attempt, max, wait, crate::protocol::unix_now()),
            StreamEvent::PartialUsage(usage) => {
                partial_usage = Some(usage);
                log.record(model, &usage);
                observer.on_usage(&usage);
                report.add_usage(&usage);
            }
            _ => {}
        };
        let result = self
            .prefix_client(auxiliary)
            .create_observed(system, tools, request, &mut on_event, None, &mut trace)
            .await;
        let usage = result.as_ref().ok().and_then(|r| r.usage).or(partial_usage);
        // A reply that arrived whole may still be no summary. Account for it,
        // and mark the request as failed in its timing.
        let reply = result.and_then(|response| {
            if let Some(usage) = &response.usage {
                log.record(model, usage);
                observer.on_usage(usage);
                report.add_usage(usage);
            }
            read_reply(&response)
        });
        trace.note_media_origins(request);
        let mut metrics = trace.metrics(
            "compact",
            request.len(),
            system.len(),
            tools.len(),
            self.last_request.as_ref().and_then(|last| last.head),
        );
        metrics["compact_trigger"] = json!(report.trigger);
        metrics["overflow_retries"] = json!(report.overflow_retries);
        log.record_transfer(
            model,
            metrics["user_image_count"].as_u64().unwrap_or(0),
            metrics["tool_image_count"].as_u64().unwrap_or(0),
            metrics["media_bytes"].as_u64().unwrap_or(0),
            metrics["total_wire_bytes"].as_u64().unwrap_or(0),
        );
        observer.on_request_end(&RequestTiming {
            request: request_no,
            model: model.to_string(),
            at,
            metrics,
            duration_ms: started.elapsed().as_millis() as u64,
            ttft_ms: first_bytes
                .map(|first| first.saturating_duration_since(started).as_millis() as u64),
            usage,
            error: match &reply {
                Ok(Reply::Summary(_)) => None,
                Ok(Reply::Unusable(why)) => Some(why.to_string()),
                Err(e) => Some(crate::llm::retry_reason(e)),
            },
        });
        reply
    }
}

enum Reply {
    Summary(String),
    /// Why another attempt is needed. Never replace history with it.
    Unusable(&'static str),
}

fn read_reply(response: &crate::llm::Response) -> Result<Reply> {
    match response.stop_reason.as_deref() {
        Some("refusal") => bail!("the model declined to summarize"),
        Some("max_tokens") => return Ok(Reply::Unusable("the summary hit max_tokens")),
        Some("pause_turn") => {
            return Ok(Reply::Unusable(
                "the model paused before completing the summary",
            ));
        }
        _ => {}
    }
    if response.stop_reason.as_deref() == Some("tool_use")
        || response
            .content
            .iter()
            .any(|block| block["type"] == "tool_use")
    {
        return Ok(Reply::Unusable(
            "the model called a tool instead of summarizing",
        ));
    }
    let summary: String = response
        .content
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    Ok(match summary.trim() {
        "" => Reply::Unusable("the model wrote no summary"),
        text => Reply::Summary(text.to_string()),
    })
}

/// Only mutate the disposable summary request after an explicit overflow.
/// Try reducing successful results before omitting entire exchanges. Keep
/// call/result pairs and the trailing instruction together, and bound retries.
fn shrink_on_overflow(request: &mut Vec<Message>, retries: u32) -> bool {
    if retries >= 4 {
        return false;
    }
    if retries < 2 {
        // Most overflows arrive with a new tool result. First try to recover
        // the normal 5% margin from the tail, leaving the cached prefix alone.
        // A second explicit overflow can reduce the remaining large outputs.
        let mut needed = if retries == 0 {
            size::messages(request) * MARGIN_PERCENT / 100
        } else {
            u64::MAX
        };
        let mut first_change = None;
        'tail: for m in (1..request.len()).rev() {
            let (prior, rest) = request.split_at_mut(m);
            for block in rest[0].content.iter_mut().rev() {
                let Some(text) = output_text(block) else {
                    continue;
                };
                if !matches!(
                    output_name(&prior[m - 1], block),
                    Some("read" | "grep" | "glob" | "code" | "bash")
                ) {
                    continue;
                }
                let head: String = text.chars().take(160).collect();
                let tail = text.char_indices().rev().nth(159).map_or(0, |(i, _)| i);
                let short = format!(
                    "{head}\n[... output shortened for summary ...]\n{}",
                    &text[tail..]
                );
                if short.len() >= text.len() {
                    continue;
                }
                needed = needed.saturating_sub(size::text(text) - size::text(&short));
                block["content"] = Value::String(short);
                first_change = Some(m);
                if needed == 0 {
                    break 'tail;
                }
            }
        }
        if let Some(first) = first_change {
            // Opaque reasoning before this boundary is still valid. Dropping
            // it would change the provider input before the first edit.
            for m in &mut request[first..] {
                m.source = None;
            }
            return true;
        }
    }
    // A single tool round may only save a few tokens in a long session.
    let target = request.len() / 2;
    if !drop_oldest(request) {
        return false;
    }
    while request.len() > target && drop_oldest(request) {}
    true
}

/// Removes the oldest exchange from a summarization request: up to the
/// next prompt of the user's, or else, within one long turn, the first
/// assistant response and its tool results. The last message (with the
/// summarization prompt) always stays. The model-bound blocks of the rest
/// are dropped, as their prefix changed. False if nothing can go.
fn drop_oldest(request: &mut Vec<Message>) -> bool {
    let last = request.len().saturating_sub(1);
    let next_prompt =
        (1..last).find(|&i| request[i].role == "user" && !has_tool_results(&request[i]));
    match next_prompt {
        Some(i) => {
            request.drain(..i);
        }
        None if request.len() >= 4
            && request[1].role == "assistant"
            && has_tool_results(&request[2]) =>
        {
            request.drain(1..3);
        }
        None => return false,
    }
    for m in request.iter_mut() {
        m.source = None;
    }
    true
}

/// Whether a request failed because it does not fit the context window.
pub(in super::super) fn is_context_overflow(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_ascii_lowercase();
    if text.contains("rate_limit")
        || text.contains("rate limit")
        || text.contains("tokens per minute")
    {
        return false;
    }
    [
        "prompt is too long",
        "context_length_exceeded",
        "exceeds the context window",
        "context window exceeded",
        "maximum context length",
        "too many tokens in the prompt",
        "input is too long",
    ]
    .iter()
    .any(|p| text.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_use(id: &str, name: &str) -> Value {
        json!({"type":"tool_use","id":id,"name":name,"input":{}})
    }

    fn tool_result(id: &str, content: Value) -> Value {
        json!({"type":"tool_result","tool_use_id":id,"content":content,"is_error":false})
    }

    #[test]
    fn overflow_preserves_unmodified_history_and_bound_reasoning() {
        let call = |id| Message {
            role: "assistant",
            content: vec![tool_use(id, "read")],
            source: Some("local/model".into()),
            at: None,
        };
        let body = "line\n".repeat(3000);
        let mut request = vec![
            Message::user(vec![json!({"type":"text","text":"goal"})]),
            call("a"),
            Message::user(vec![tool_result("a", json!(body))]),
            call("b"),
            Message::user(vec![tool_result("b", json!(body))]),
            Message::user(vec![json!({"type":"text","text":PROMPT})]),
        ];
        assert!(shrink_on_overflow(&mut request, 0));
        assert_eq!(request[1].source.as_deref(), Some("local/model"));
        assert_eq!(request[2].content[0]["content"], body);
        assert_eq!(request[3].source.as_deref(), Some("local/model"));
        assert_ne!(request[4].content[0]["content"], body);
        assert_eq!(request[5].content[0]["text"], PROMPT);
        assert!(shrink_on_overflow(&mut request, 1));
        assert_eq!(request[3].source, None);
        assert!(!shrink_on_overflow(&mut request, 4));
    }

    #[test]
    fn only_a_complete_text_reply_is_a_summary() {
        let reply = |stop: &str, content: Value| {
            read_reply(&crate::llm::Response {
                content: vec![content],
                stop_reason: Some(stop.into()),
                ..Default::default()
            })
        };
        let text = json!({"type":"text","text":" handoff "});
        assert!(matches!(reply("end_turn", text.clone()), Ok(Reply::Summary(s)) if s == "handoff"));
        assert!(matches!(
            reply("max_tokens", text.clone()),
            Ok(Reply::Unusable(_))
        ));
        assert!(matches!(
            reply("tool_use", tool_use("a", "read")),
            Ok(Reply::Unusable(_))
        ));
        assert!(matches!(
            reply("end_turn", tool_use("a", "read")),
            Ok(Reply::Unusable(_))
        ));
        assert!(matches!(
            reply("end_turn", json!({"type":"text","text":" "})),
            Ok(Reply::Unusable(_))
        ));
        assert!(reply("refusal", text).is_err());
    }
}
