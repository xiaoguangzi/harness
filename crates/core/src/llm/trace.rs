//! Request-local measurements. Never retain payloads, URLs or credentials.
use super::{Message, StreamEvent};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

// Only compare the effective, history-independent fields. No prompt, cache
// key or fingerprint is ever included in an event. The tools are already
// serialized for the size measurement, so keep their exact order here too.
#[derive(Clone, Copy)]
pub(crate) struct PromptHead {
    system: u64,
    tools: u64,
    settings: u64,
}

impl PromptHead {
    pub(super) fn from_body(body: &serde_json::Value, tools: &[u8]) -> Self {
        fn fingerprint(value: impl Hash) -> u64 {
            let mut hasher = DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        }
        Self {
            system: fingerprint((&body["system"], &body["instructions"])),
            tools: fingerprint(tools),
            settings: fingerprint((
                &body["model"],
                &body["prompt_cache_key"],
                &body["cache_control"],
                &body["thinking"],
                &body["output_config"],
                &body["reasoning"],
                &body["reasoning_effort"],
                &body["max_tokens"],
                &body["max_output_tokens"],
            )),
        }
    }

    fn compare(self, main: Self) -> serde_json::Value {
        serde_json::json!({
            "system_matches": self.system == main.system,
            "tools_match": self.tools == main.tools,
            "settings_match": self.settings == main.settings,
        })
    }
}

static ACTIVE: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

struct Active(String);
impl Drop for Active {
    fn drop(&mut self) {
        let mut counts = ACTIVE.lock().unwrap();
        if let Some(n) = counts.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                counts.remove(&self.0);
            }
        }
    }
}

#[derive(Default, Debug, Clone, serde::Serialize)]
pub(crate) struct Attempt {
    pub start_ms: u64,
    pub provider_inflight: usize,
    pub tool_schema_bytes: usize,
    pub request_bytes: usize,
    pub image_count: usize,
    pub media_bytes: usize,
    /// Of the media sent, what the user uploaded and what tools produced.
    pub user_image_count: usize,
    pub tool_image_count: usize,
    pub user_media_bytes: usize,
    pub tool_media_bytes: usize,
    pub wire_bytes: usize,
    pub serialize_ms: u64,
    pub status: Option<u16>,
    pub headers_ms: Option<u64>,
    pub first_byte_ms: Option<u64>,
    pub first_output_ms: Option<u64>,
    pub max_chunk_gap_ms: u64,
    pub response_bytes: usize,
    pub thinking_bytes: usize,
    pub text_bytes: usize,
    pub tool_input_bytes: usize,
    pub duration_ms: u64,
    pub error_kind: Option<&'static str>,
    pub retry_after_ms: Option<u64>,
    pub planned_backoff_ms: Option<u64>,
    pub backoff_ms: Option<u64>,
    pub partial_usage: Option<super::Usage>,
}

#[derive(Default)]
pub(crate) struct Trace {
    pub head: Option<PromptHead>,
    pub attempts: Vec<Attempt>,
    origin: Option<Instant>,
    started_at_ms: u64,
    last_chunk: Option<Instant>,
    pub hooks_ms: u64,
    pub effort: Option<String>,
    pub output_limit: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub stop_reason: Option<String>,
    sent: Option<Instant>,
    active: Option<Active>,
}
pub(crate) fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

impl Trace {
    pub fn new(start: Instant) -> Self {
        Self {
            origin: Some(start),
            started_at_ms: ms(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()),
            ..Self::default()
        }
    }
    pub fn send(&mut self, provider: &str, plain: usize, wire: usize, serialize: Duration) {
        let mut counts = ACTIVE.lock().unwrap();
        let n = counts.entry(provider.to_owned()).or_default();
        *n += 1;
        let now = Instant::now();
        self.sent = Some(now);
        self.last_chunk = None;
        self.attempts.push(Attempt {
            start_ms: self.origin.map_or(0, |t| ms(now.duration_since(t))),
            provider_inflight: *n,
            request_bytes: plain,
            wire_bytes: wire,
            serialize_ms: ms(serialize),
            ..Default::default()
        });
        drop(counts);
        self.active = Some(Active(provider.to_owned()));
    }
    pub fn last(&mut self) -> &mut Attempt {
        self.attempts.last_mut().unwrap()
    }
    pub fn elapsed(&self) -> u64 {
        ms(self.sent.unwrap().elapsed())
    }
    pub fn event(&mut self, event: &StreamEvent<'_>) {
        match event {
            StreamEvent::ResponseBytes(n) if *n > 0 => {
                let elapsed = self.elapsed();
                let gap = self
                    .last_chunk
                    .replace(Instant::now())
                    .map_or(0, |t| ms(t.elapsed()));
                let a = self.last();
                a.max_chunk_gap_ms = a.max_chunk_gap_ms.max(gap);
                a.first_byte_ms.get_or_insert(elapsed);
                a.response_bytes += n;
            }
            StreamEvent::TextDelta(s)
            | StreamEvent::ThinkingDelta(s)
            | StreamEvent::ToolInputDelta(s)
                if !s.is_empty() =>
            {
                match event {
                    StreamEvent::ThinkingDelta(_) => self.last().thinking_bytes += s.len(),
                    StreamEvent::TextDelta(_) => self.last().text_bytes += s.len(),
                    _ => self.last().tool_input_bytes += s.len(),
                }
                self.output()
            }
            StreamEvent::ToolInputStart(_) => self.output(),
            StreamEvent::PartialUsage(u) => self.last().partial_usage = Some(*u),
            _ => {}
        }
    }
    fn output(&mut self) {
        if self.last().first_output_ms.is_none() {
            self.last().first_output_ms = Some(self.elapsed());
        }
    }
    pub fn finish(&mut self, error: Option<&'static str>) {
        if self.active.take().is_some() {
            self.last().duration_ms = self.elapsed();
            self.last().error_kind = error;
        }
    }
}

impl Trace {
    /// Record what fraction of the request's media came from the user and
    /// what from tool previews, counted on the conversation messages before
    /// protocol lifting moves tool images beside tool results. The wire count
    /// (from the final request body) stays the total.
    pub fn note_media_origins(&mut self, messages: &[Message]) {
        let (user_images, tool_images, user_bytes, tool_bytes) = media_origins(messages);
        for attempt in &mut self.attempts {
            attempt.user_image_count = user_images;
            attempt.tool_image_count = tool_images;
            attempt.user_media_bytes = user_bytes;
            attempt.tool_media_bytes = tool_bytes;
        }
    }

    pub fn metrics(
        &self,
        kind: &str,
        history: usize,
        system: usize,
        tools: usize,
        previous: Option<PromptHead>,
    ) -> serde_json::Value {
        let last = self.attempts.last();
        // Origin split only means something when media actually went out.
        let split = last.filter(|a| a.image_count > 0 || a.media_bytes > 0);
        serde_json::json!({
            "compared_to_main":self.head.zip(previous).map(|(now, last)| now.compare(last)),
            "effort":self.effort, "max_output_tokens":self.output_limit,
            "reasoning_tokens":self.reasoning_tokens, "stop_reason":self.stop_reason,
            "started_at_ms":self.started_at_ms,"request_hooks_ms":self.hooks_ms,
            "tool_schema_bytes":last.map(|a|a.tool_schema_bytes),
            "purpose":kind, "history_messages":history,"system_bytes":system,"tool_count":tools,
            "request_bytes":last.map(|a|a.request_bytes),
            "wire_bytes":last.map(|a|a.wire_bytes),
            "image_count":last.map(|a|a.image_count),
            "media_bytes":last.map(|a|a.media_bytes),
            "user_image_count":split.map(|a|a.user_image_count),
            "tool_image_count":split.map(|a|a.tool_image_count),
            "user_media_bytes":split.map(|a|a.user_media_bytes),
            "tool_media_bytes":split.map(|a|a.tool_media_bytes),
            "total_wire_bytes":self.attempts.iter().map(|a|a.wire_bytes).sum::<usize>(),
            "http_status":last.and_then(|a|a.status),
            "first_output_ms":last.and_then(|a|a.first_output_ms.map(|t|t+a.start_ms)),
            "backoff_ms":self.attempts.iter().filter_map(|a|a.backoff_ms).sum::<u64>(),
            "attempts":self.attempts,
            "stream_ms":last.and_then(|a|a.first_byte_ms.map(|t|a.duration_ms.saturating_sub(t))),
        })
    }
}

/// (user images, tool images, user media bytes, tool media bytes) in the
/// messages sent: top-level blocks are the user's, blocks inside a tool
/// result are tool previews.
fn media_origins(messages: &[Message]) -> (usize, usize, usize, usize) {
    #[derive(Default)]
    struct Counts {
        user_images: usize,
        tool_images: usize,
        user_bytes: usize,
        tool_bytes: usize,
    }
    fn walk(blocks: &[serde_json::Value], user: bool, counts: &mut Counts) {
        for block in blocks {
            match block["type"].as_str() {
                Some("tool_result") => {
                    if let Some(parts) = block["content"].as_array() {
                        walk(parts, false, counts);
                    }
                }
                Some("image" | "document") => {
                    if block["source"]["type"] == "base64" {
                        let bytes = block["source"]["data"].as_str().map_or(0, str::len);
                        if user {
                            counts.user_bytes += bytes;
                        } else {
                            counts.tool_bytes += bytes;
                        }
                    }
                    if block["type"] == "image" {
                        if user {
                            counts.user_images += 1;
                        } else {
                            counts.tool_images += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut counts = Counts::default();
    for message in messages.iter().filter(|m| m.role == "user") {
        walk(&message.content, true, &mut counts);
    }
    (
        counts.user_images,
        counts.tool_images,
        counts.user_bytes,
        counts.tool_bytes,
    )
}

pub(super) fn reasoning_tokens(usage: &serde_json::Value) -> Option<u64> {
    usage["output_tokens_details"]["reasoning_tokens"]
        .as_u64()
        .or_else(|| usage["completion_tokens_details"]["reasoning_tokens"].as_u64())
        .or_else(|| usage["reasoning_tokens"].as_u64())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn media_origins_separate_user_uploads_from_tool_previews() {
        let image = |data: &str| json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":data}});
        let messages = vec![
            Message::user(vec![
                image("AAAA"),
                json!({"type":"tool_result","tool_use_id":"c1","content":[
                    image("BB"),
                    json!({"type":"document","source":{"type":"base64","data":"CCC"}})
                ]}),
            ]),
            Message::user(vec![json!({"type":"text","text":"no image"})]),
        ];
        assert_eq!(media_origins(&messages), (1, 1, 4, 5));
    }

    #[test]
    fn concurrency_is_provider_scoped_and_released_on_cancel_and_failure() {
        let start = |name: &str| {
            let mut trace = Trace::new(Instant::now());
            trace.send(name, 100, 50, Duration::ZERO);
            trace
        };
        let first = start("fixture-a");
        let mut second = start("fixture-a");
        assert_eq!(second.last().provider_inflight, 2);
        assert_eq!(start("fixture-b").last().provider_inflight, 1);
        drop(first);
        second.finish(Some("timeout"));
        assert_eq!(start("fixture-a").last().provider_inflight, 1);
    }
}
