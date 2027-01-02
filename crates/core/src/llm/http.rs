//! HTTP plumbing shared by the protocol backends: POST, when to send a
//! failed request again, and an SSE reader.

use std::fmt;
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use flate2::{Compression, write::GzEncoder};
use futures::StreamExt;
use reqwest::header::HeaderMap;
use serde_json::Value;

use super::StreamEvent;

/// How many times a request that failed in passing is sent again.
pub const MAX_RETRIES: u32 = 3;
/// How many times, when the API is overloaded or rate-limited: those are
/// waited out for about five minutes.
pub const MAX_OVERLOAD_RETRIES: u32 = 10;
/// The longest wait between attempts without a `retry-after`.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A `retry-after` asking for longer than this is not waited for.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(600);
/// Bodies smaller than this go uncompressed.
const GZIP_MIN_BYTES: usize = 1024;
/// Max wait before the first SSE chunk arrives (allows long reasoning TTFT).
const FIRST_CHUNK_TIMEOUT: Duration = Duration::from_secs(240);
/// Max silence between SSE chunks once streaming has started.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// Marks an error after which the same request is worth sending again: the
/// connection failed or broke while the response streamed in, or the API
/// reported a passing failure. Its text is the error message (or the
/// context), so messages read as before.
#[derive(Debug)]
pub struct Transient {
    message: String,
    /// The API is overloaded or rate-limited, so it is waited out longer.
    overloaded: bool,
    /// How long the server asked to wait.
    retry_after: Option<Duration>,
}

impl Transient {
    pub fn new(message: String) -> Self {
        Self {
            message,
            overloaded: false,
            retry_after: None,
        }
    }
}

impl fmt::Display for Transient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// An error status the API answered with, which sending the same request
/// again would not change. Its text is the error message.
#[derive(Debug)]
pub struct StatusError {
    pub status: u16,
    message: String,
}

impl fmt::Display for StatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The status of a request that failed with `error`, if it got an answer.
pub fn status(error: &anyhow::Error) -> Option<u16> {
    error.downcast_ref::<StatusError>().map(|e| e.status)
}

/// When to send a request that failed with `error` again, as attempt
/// `attempt` (from 1), and how many attempts that kind of failure gets:
/// `None` if it is not [`Transient`] or its attempts are spent. The wait
/// doubles from 1 s up to a minute, less up to a quarter at random so that
/// clients failing together do not retry together (as Anthropic's SDKs
/// do), unless the server said how long.
pub fn retry_delay(error: &anyhow::Error, attempt: u32) -> Option<(Duration, u32)> {
    let transient = error.downcast_ref::<Transient>()?;
    let max = if transient.overloaded {
        MAX_OVERLOAD_RETRIES
    } else {
        MAX_RETRIES
    };
    if attempt == 0 || attempt > max {
        return None;
    }
    let backoff = Duration::from_secs(1 << (attempt - 1).min(6))
        .min(MAX_BACKOFF)
        .mul_f64(1.0 - 0.25 * random_fraction());
    match transient.retry_after {
        Some(wait) if wait > MAX_RETRY_AFTER => None,
        Some(wait) => Some((wait, max)),
        None => Some((backoff, max)),
    }
}

/// A number from 0 to 1, different each call; not for anything secret.
fn random_fraction() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    // Each `RandomState` is keyed apart from the last.
    let bits = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

/// An error the API reported in the stream; `kind` is its error type or
/// code. Overload and server errors are transient.
pub fn stream_error(message: String, kind: &str) -> anyhow::Error {
    match kind {
        "overloaded_error" | "rate_limit_error" | "rate_limit_exceeded" => {
            anyhow::Error::msg(Transient {
                message,
                overloaded: true,
                retry_after: None,
            })
        }
        "api_error" | "server_error" => anyhow::Error::msg(Transient::new(message)),
        _ => anyhow::Error::msg(message),
    }
}

/// A stable category without copying provider error bodies into the attempt log.
pub(super) fn stream_failure(error: &anyhow::Error) -> &'static str {
    if let Some(e) = error.downcast_ref::<Transient>() {
        if e.message.starts_with("stream stalled") {
            return "stream_timeout";
        }
        if e.message.starts_with("stream ended") {
            return "unexpected_eof";
        }
        if e.overloaded {
            return "overloaded";
        }
    }
    if error.is::<serde_json::Error>() {
        "invalid_json"
    } else {
        "stream"
    }
}

/// POSTs `body` as JSON, gzip-compressed with `gzip`. Only a successful
/// response is returned; a connection failure or a retryable status (408,
/// 409, 429, 5xx, 529) is a [`Transient`] error, for the caller to send the
/// request again.
pub async fn post(
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    body: &Value,
    gzip: bool,
    provider: &str,
    trace: &mut super::trace::Trace,
) -> Result<reqwest::Response> {
    let encoding = Instant::now();
    let plain = serde_json::to_vec(body).context("serializing the request")?;
    let compressed = if gzip { compress(&plain)? } else { None };
    let mut req = http.post(url);
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        req = req.header("content-type", "application/json");
    }
    for (k, v) in headers {
        // These describe the bytes actually sent.
        if !k.eq_ignore_ascii_case("content-encoding") && !k.eq_ignore_ascii_case("content-length")
        {
            req = req.header(k, v);
        }
    }
    let schema_bytes = {
        let schema = body
            .get("tools")
            .map(serde_json::to_vec)
            .transpose()?
            .unwrap_or_default();
        trace.head = Some(super::trace::PromptHead::from_body(body, &schema));
        schema.len()
    };
    trace.send(
        provider,
        plain.len(),
        compressed.as_ref().map_or(plain.len(), Vec::len),
        encoding.elapsed(),
    );
    // Observe the effective body after model and gateway overrides.
    trace.effort = body["reasoning"]["effort"]
        .as_str()
        .or_else(|| body["output_config"]["effort"].as_str())
        .or_else(|| body["reasoning_effort"].as_str())
        .map(str::to_owned);
    trace.output_limit = body["max_output_tokens"]
        .as_u64()
        .or_else(|| body["max_tokens"].as_u64());
    trace.last().tool_schema_bytes = schema_bytes;
    media_stats(&body["messages"], trace.last());
    media_stats(&body["input"], trace.last());
    req = match compressed {
        Some(bytes) => req.header("content-encoding", "gzip").body(bytes),
        None => req.body(plain),
    };
    let response = req.send().await;
    if let Err(e) = &response {
        trace.finish(Some(if e.is_timeout() {
            "timeout"
        } else if e.is_connect() {
            "connect"
        } else {
            "send"
        }));
    }
    let resp = match response {
        Ok(resp) => resp,
        // Includes HTTP/2 streams reset before the response arrived.
        Err(e) if e.is_connect() || e.is_timeout() || e.is_request() => {
            return Err(
                anyhow::Error::new(e).context(Transient::new(format!("sending request to {url}")))
            );
        }
        Err(e) => return Err(anyhow::Error::new(e).context(format!("sending request to {url}"))),
    };
    let status = resp.status();
    trace.last().status = Some(status.as_u16());
    trace.last().headers_ms = Some(trace.elapsed());
    if status.is_success() {
        return Ok(resp);
    }
    let retry_after = retry_after(resp.headers());
    let text = resp.text().await.unwrap_or_default();
    trace.last().response_bytes = text.len();
    trace.last().retry_after_ms = retry_after.map(super::trace::ms);
    trace.finish(Some("http"));
    let message = format!("API error {status} from {url}: {text}");
    Err(match status.as_u16() {
        429 | 529 => anyhow::Error::msg(Transient {
            message,
            overloaded: true,
            retry_after,
        }),
        s @ (408 | 409 | 500..) => {
            let overloaded = s >= 500 && text.contains("overloaded");
            anyhow::Error::msg(Transient {
                message,
                overloaded,
                retry_after,
            })
        }
        status => anyhow::Error::msg(StatusError { status, message }),
    })
}

/// `body` gzip-compressed, unless it is small or compression saves nothing.
fn compress(body: &[u8]) -> Result<Option<Vec<u8>>> {
    if body.len() < GZIP_MIN_BYTES {
        return Ok(None);
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(body).context("compressing the request")?;
    let compressed = encoder.finish().context("compressing the request")?;
    Ok((compressed.len() < body.len()).then_some(compressed))
}

/// The wait a response asks for: `retry-after-ms`, or `retry-after` in
/// seconds.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let number = |name: &str| {
        let value: f64 = headers.get(name)?.to_str().ok()?.trim().parse().ok()?;
        (value.is_finite() && value >= 0.0).then_some(value)
    };
    number("retry-after-ms")
        .map(|ms| Duration::from_secs_f64(ms / 1000.0))
        .or_else(|| number("retry-after").map(Duration::from_secs_f64))
}

/// Feeds each SSE `data:` payload, parsed as JSON, to `on_data` until it
/// returns true. Non-JSON payloads such as `[DONE]` are skipped. A stream
/// that breaks off, or ends before `on_data` is done, is a [`Transient`]
/// error saying how far it got; `last` names the event that should end it.
pub async fn read_sse(
    resp: reqwest::Response,
    last: &str,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
    mut on_data: impl FnMut(&Value, &mut (dyn FnMut(StreamEvent) + Send)) -> Result<bool>,
) -> Result<()> {
    // Buffer raw bytes: a chunk boundary can split a multi-byte UTF-8
    // character, so only decode once a whole event has arrived.
    let mut buf: Vec<u8> = Vec::new();
    let mut scan_from: usize = 0;
    let mut progress = Progress::new();
    let mut stream = resp.bytes_stream();
    loop {
        let idle_limit = if progress.events == 0 {
            FIRST_CHUNK_TIMEOUT
        } else {
            STREAM_IDLE_TIMEOUT
        };
        let next = match tokio::time::timeout(idle_limit, stream.next()).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                return Err(anyhow::Error::msg(Transient::new(format!(
                    "stream stalled for {}s {progress}",
                    idle_limit.as_secs()
                ))));
            }
        };
        let chunk =
            next.with_context(|| Transient::new(format!("reading response stream {progress}")))?;
        progress.last_data = Instant::now();
        on_event(StreamEvent::ResponseBytes(chunk.len()));
        buf.extend(chunk.iter().filter(|&&b| b != b'\r'));
        // An SSE event ends with a blank line.
        while let Some(rel) = buf[scan_from..].windows(2).position(|w| w == b"\n\n") {
            let end = scan_from + rel;
            let raw: Vec<u8> = buf.drain(..end + 2).collect();
            scan_from = 0;
            let event = String::from_utf8_lossy(&raw);
            for data in event.lines().filter_map(|l| l.strip_prefix("data:")) {
                let data = data.trim();
                if data == last {
                    return Ok(());
                }
                if !data.starts_with('{') {
                    continue;
                }
                let value: Value = serde_json::from_str(data)
                    .with_context(|| format!("parsing stream event: {data}"))?;
                progress.saw(&value);
                if on_data(&value, on_event)? {
                    return Ok(());
                }
            }
        }
        scan_from = buf.len().saturating_sub(1);
    }
    Err(anyhow::Error::msg(Transient::new(format!(
        "stream ended before {last} {progress}"
    ))))
}

/// How far a response stream got, for errors: whether it broke off after a
/// long silence (an idle timeout on the way) or while data was flowing.
struct Progress {
    start: Instant,
    last_data: Instant,
    events: usize,
    /// The latest event's type, with its delta's type if it has one.
    last_event: String,
}

impl Progress {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            start: now,
            last_data: now,
            events: 0,
            last_event: String::new(),
        }
    }

    fn saw(&mut self, event: &Value) {
        self.events += 1;
        self.last_event.clear();
        self.last_event
            .push_str(event["type"].as_str().unwrap_or("?"));
        if let Some(delta) = event["delta"]["type"].as_str() {
            self.last_event.push('/');
            self.last_event.push_str(delta);
        }
    }
}

impl fmt::Display for Progress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (total, idle) = (
            self.start.elapsed().as_secs_f64(),
            self.last_data.elapsed().as_secs_f64(),
        );
        write!(
            f,
            "after {total:.1}s, {idle:.1}s since the last data ({} events",
            self.events
        )?;
        if self.events > 0 {
            write!(f, ", the last {}", self.last_event)?;
        }
        f.write_str(")")
    }
}

// Inspect only typed content in the final request. Bytes count encoded payload
// before optional gzip, without retaining data or scanning arbitrary tool JSON.
fn media_stats(v: &Value, stats: &mut super::trace::Attempt) {
    if let Some(parts) = v.as_array() {
        for part in parts {
            media_stats(part, stats);
        }
        return;
    }
    let (image, data) = match v["type"].as_str() {
        Some("image" | "document") => (v["type"] == "image", v["source"]["data"].as_str()),
        Some("input_image") => (true, v["image_url"].as_str()),
        Some("image_url") => (true, v["image_url"]["url"].as_str()),
        Some("input_file") => (false, v["file_data"].as_str()),
        Some("file") => (false, v["file"]["file_data"].as_str()),
        _ => {
            if v["content"].is_array() {
                media_stats(&v["content"], stats);
            }
            if v["output"].is_array() {
                media_stats(&v["output"], stats);
            }
            return;
        }
    };
    stats.image_count += usize::from(image);
    if let Some(data) = data {
        stats.media_bytes += if data.starts_with("data:") {
            data.split_once(',').map_or(0, |(_, s)| s.len())
        } else if v["source"]["type"] == "base64" {
            data.len()
        } else {
            0
        };
    }
}

#[test]
fn metrics_count_all_protocols_without_counting_tool_arguments() {
    let mut stats = super::trace::Attempt::default();
    media_stats(
        &serde_json::json!([
            {"role":"user","content":[{"type":"tool_result","content":[
               {"type":"image","source":{"type":"base64","data":"ABCD"}},
               {"type":"document","source":{"type":"base64","data":"AAAA"}}
            ]}]},
            {"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/jpeg;base64,BBBB"}}]},
            {"type":"input_image","image_url":"data:image/png;base64,CCCC"},
            {"type":"function_call","arguments":"data:image/png;base64,ignored"}
        ]),
        &mut stats,
    );
    assert_eq!((stats.image_count, stats.media_bytes), (3, 16));
}
