//! Wire events shared by the one-shot `stream-json` output and the desktop
//! task stream. The JSON shape here is the public protocol; the TypeScript
//! `TaskEvent` union in `packages/sdk` mirrors it.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};

use crate::llm::Usage;

/// Seconds since the Unix epoch. All event `at` fields use this unit;
/// elapsed times (`duration_ms`, `ttft_ms`) are milliseconds.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How full the context window is.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Context {
    pub used_tokens: u64,
    pub context_window_size: u64,
    pub used_percentage: u64,
}

impl Context {
    pub fn new(used: u64, window: u64) -> Self {
        Self {
            used_tokens: used,
            context_window_size: window,
            used_percentage: used.saturating_mul(100).checked_div(window).unwrap_or(0),
        }
    }
}

/// A plain text delta or note in the transcript.
#[derive(Debug, Serialize)]
pub struct Text<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    pub text: &'a str,
}

impl<'a> Text<'a> {
    pub fn text(text: &'a str) -> Self {
        Self { kind: "text", text }
    }

    pub fn note(text: &'a str) -> Self {
        Self { kind: "note", text }
    }
}

/// Reasoning text, with `complete` when replayed from history.
#[derive(Debug, Serialize)]
pub struct Thinking<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    pub text: &'a str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub complete: bool,
}

impl<'a> Thinking<'a> {
    pub fn delta(text: &'a str) -> Self {
        Self {
            kind: "thinking",
            text,
            complete: false,
        }
    }

    pub fn complete(text: &'a str) -> Self {
        Self {
            kind: "thinking",
            text,
            complete: true,
        }
    }
}

/// A tool call; `id` is absent when the model stream gave none.
#[derive(Debug, Serialize)]
pub struct ToolCall<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<&'a str>,
    pub name: &'a str,
    pub input: &'a Value,
    /// When the call started, Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

impl<'a> ToolCall<'a> {
    pub fn new(id: Option<&'a str>, name: &'a str, input: &'a Value) -> Self {
        Self {
            kind: "tool_call",
            id,
            name,
            input,
            at: None,
        }
    }

    /// Sets when the call started (Unix seconds).
    pub fn with_at(mut self, at: u64) -> Self {
        self.at = Some(at);
        self
    }
}

/// A tool result, with its media blocks.
#[derive(Debug, Serialize)]
pub struct ToolResult<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<&'a str>,
    pub name: &'a str,
    pub content: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<&'a [Value]>,
    pub is_error: bool,
    /// When the result was recorded, Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// How long the call ran, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

impl<'a> ToolResult<'a> {
    pub fn new(
        id: Option<&'a str>,
        name: &'a str,
        content: &'a str,
        images: Option<&'a [Value]>,
        is_error: bool,
    ) -> Self {
        Self {
            kind: "tool_result",
            id,
            name,
            content,
            images,
            is_error,
            at: None,
            duration_ms: None,
        }
    }

    /// Sets when the result was recorded (Unix seconds) and how long the
    /// call took (milliseconds).
    pub fn with_timing(mut self, at: u64, duration_ms: u64) -> Self {
        self.at = Some(at);
        self.duration_ms = Some(duration_ms);
        self
    }
}

/// A user message with its attachment labels and images.
#[derive(Debug, Serialize)]
pub struct UserMessage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    pub text: &'a str,
    pub attachments: Vec<String>,
    pub warnings: Vec<String>,
    pub images: Vec<Value>,
    /// Submission time in Unix seconds, before any queue wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// Zero-based index of this prompt among the conversation's user prompts.
    /// Absent for local-only, compact, or steering notices that are not a
    /// completed user-message boundary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<usize>,
}

impl<'a> UserMessage<'a> {
    pub fn new(
        text: &'a str,
        attachments: Vec<String>,
        warnings: Vec<String>,
        images: Vec<Value>,
    ) -> Self {
        Self {
            kind: "user",
            text,
            attachments,
            warnings,
            images,
            at: None,
            turn: None,
        }
    }

    pub fn with_turn(mut self, turn: Option<usize>) -> Self {
        self.turn = turn;
        self
    }
}

/// A hook message, shown to the user as a notice.
#[derive(Debug, Serialize)]
pub struct Hook<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    pub message: &'a str,
}

impl<'a> Hook<'a> {
    pub fn new(message: &'a str) -> Self {
        Self {
            kind: "hook",
            message,
        }
    }
}

/// A retry notice. The desktop reports the wait in seconds; the one-shot
/// stream keeps milliseconds.
#[derive(Debug, Serialize)]
pub struct Retry<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    pub message: &'a str,
    pub attempt: u32,
    pub max: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    /// When the retry was decided, Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

impl<'a> Retry<'a> {
    pub fn seconds(message: &'a str, attempt: u32, max: u32, wait: u64) -> Self {
        Self {
            kind: "retry",
            message,
            attempt,
            max,
            wait: Some(wait),
            wait_ms: None,
            at: None,
        }
    }

    pub fn millis(message: &'a str, attempt: u32, max: u32, wait_ms: u64) -> Self {
        Self {
            kind: "retry",
            message,
            attempt,
            max,
            wait: None,
            wait_ms: Some(wait_ms),
            at: None,
        }
    }

    /// Sets when the retry was decided (Unix seconds).
    pub fn with_at(mut self, at: u64) -> Self {
        self.at = Some(at);
        self
    }
}

/// A model request's timing and token counts: emitted once when the request
/// finishes, whether it succeeded or failed. `request` counts model requests
/// in the turn from 1; `ttft_ms` is from the request starting to its first
/// response bytes; `usage` is the request's token counts when reported.
#[derive(Debug, Serialize)]
pub struct Request<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    pub request: u64,
    pub model: &'a str,
    /// When the request started, Unix seconds.
    pub at: u64,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<&'a Usage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'a str>,
    pub ok: bool,
}

impl<'a> Request<'a> {
    pub fn new(
        request: u64,
        model: &'a str,
        at: u64,
        duration_ms: u64,
        ttft_ms: Option<u64>,
        usage: Option<&'a Usage>,
        error: Option<&'a str>,
    ) -> Self {
        Self {
            kind: "request",
            request,
            model,
            at,
            duration_ms,
            ttft_ms,
            usage,
            error,
            ok: error.is_none(),
        }
    }
}

/// The advisor consultation lifecycle.
#[derive(Debug, Serialize)]
pub struct Advisor<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    pub model: &'a str,
}

impl<'a> Advisor<'a> {
    pub fn new(model: &'a str) -> Self {
        Self {
            kind: "advisor",
            model,
        }
    }
}

/// The `text_end` marker, carrying when a reply was completed if known.
pub fn text_end(at: Option<u64>) -> Value {
    let mut event = json!({"type": "text_end"});
    if let Some(at) = at {
        event["at"] = json!(at);
    }
    event
}

/// `thinking_end` with how long the reasoning took.
pub fn thinking_end(elapsed_seconds: f64) -> Value {
    json!({"type": "thinking_end", "elapsed_seconds": elapsed_seconds})
}

/// The `context` event, with the fields of [`Context`].
pub fn context(used: u64, window: u64) -> Value {
    let mut event = serde_json::to_value(Context::new(used, window)).expect("context serializes");
    event["type"] = json!("context");
    event
}
