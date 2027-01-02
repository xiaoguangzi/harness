//! The agent loop: send the conversation, run any requested tools, send the
//! results back, and repeat until the model ends its turn.

mod calls;
pub(crate) use calls::AdvisorTool;
mod compact;
mod deferred;
mod fold;
mod inbox;
mod steer;
mod usage;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::extensions::hooks::{self, Event, Hooks, Outcome};
use crate::llm::{Client, Message, Response, StreamEvent, ToolDef, Usage, advisor};
use crate::security::permissions::{Mode, Permissions};
use crate::session::checkpoint::FileHistory;
use crate::subagent::Subagents;
use crate::tools::shells::Shells;
use crate::tools::{ToolOutput, ToolRegistry};

pub(crate) use calls::{may_read_for_edit, next_nested_id, run_nested};
pub use compact::{Compaction, is_compacted};
use compact::{Due, Relief};
pub use inbox::Inbox;
pub use steer::sent_while_working;
pub use usage::UsageLog;

/// Told to the model about a turn the user cancelled.
/// Protocol repair for a result that the executor never delivered before restart.
pub const MISSING_RESULT: &str = "Harness stopped before recording this result. Check for partial effects before retrying. Remote work may still be running.";
pub const INTERRUPTED: &str = "[Interrupted by the user]";
/// Tells the model plan mode went on or off.
const PLAN_ON: &str = "<permission-mode>Plan mode is on: research with the tools that only read, then present a plan for \
the user to approve. Don't change files or run commands that change things; such calls are refused until the user \
turns plan mode off.</permission-mode>";
const PLAN_OFF: &str = "<permission-mode>Plan mode is off: you may change things now, such as carrying out the plan \
the user approved.</permission-mode>";
/// Starts the block that tells the model when the user sent a message.
pub const TIMESTAMP_START: &str = "<timestamp>";
/// How the snapshot of the git repository a session starts with begins.
pub const GIT_STATUS_START: &str = "<git-status>";
/// Comes before a `/btw` question.
const SIDE_QUESTION: &str = "A side question from the user, about the conversation so far. Answer it briefly from what \
you already know, without calling any tools; neither the question nor your answer is kept in the conversation, so \
don't start or plan any work.";

/// Read-only view of the conversation at a save boundary. Subagent snapshots
/// only clone the tail they need instead of serializing the whole history.
pub(crate) trait RoundSnapshot {
    fn conversation(&self) -> Vec<Message>;
    fn round_len(&self) -> usize;
    fn round_tail(&self, from: usize) -> Vec<Message>;
    /// Increments whenever the history is rewritten, truncated or restored.
    fn round_epoch(&self) -> u64;
}

/// Gets the conversation so far, if it asks for it.
pub(crate) type OnRound = Arc<dyn Fn(&dyn RoundSnapshot, bool) -> Result<()> + Send + Sync>;

impl RoundSnapshot for Agent {
    fn conversation(&self) -> Vec<Message> {
        Agent::conversation(self)
    }

    fn round_len(&self) -> usize {
        self.archived_messages.len() + self.messages.len()
    }

    fn round_tail(&self, from: usize) -> Vec<Message> {
        self.conversation_from(from)
    }

    fn round_epoch(&self) -> u64 {
        self.history_epoch
    }
}

/// Receives progress events so the frontend decides how to display them.
pub trait Observer: Send {
    /// A fragment of assistant text, as it streams in.
    fn on_text_delta(&mut self, text: &str);
    /// The current text block is complete.
    fn on_text_end(&mut self);
    /// A request to the model is about to be sent.
    fn on_request_start(&mut self) {}
    /// `on_request_start` with when the request began, Unix seconds.
    fn on_request_start_at(&mut self, _at: u64) {
        self.on_request_start();
    }
    /// The first bytes of the response arrived: time to first token/byte
    /// from `on_request_start`. Not called for a request that got no bytes.
    fn on_response_start(&mut self) {}
    fn on_response_bytes(&mut self, _bytes: usize) {}
    /// A fragment of the model's reasoning; empty when reasoning starts
    /// without visible text.
    fn on_thinking_delta(&mut self, _text: &str) {}
    /// The model started writing a call to `name`; its JSON input follows
    /// in fragments.
    fn on_tool_input_start(&mut self, _name: &str) {}
    fn on_tool_input_delta(&mut self, _json: &str) {}
    fn on_tool_call(&mut self, name: &str, input: &Value);
    fn on_tool_result(&mut self, name: &str, output: &ToolOutput);
    /// Identifies calls independently of their tool name, including repeated
    /// calls to the same tool in one batch. Existing observers keep working.
    fn on_tool_call_id(&mut self, _id: &str, name: &str, input: &Value) {
        self.on_tool_call(name, input);
    }
    fn on_tool_result_id(&mut self, _id: &str, name: &str, output: &ToolOutput) {
        self.on_tool_result(name, output);
    }
    /// `on_tool_call_id` with when the call began, Unix seconds.
    fn on_tool_call_timed(&mut self, id: &str, name: &str, input: &Value, _at: u64) {
        self.on_tool_call_id(id, name, input);
    }
    /// A tool call to `id` finished after `duration` (from
    /// `on_tool_call_timed`), `at` being when the result was recorded
    /// (Unix seconds). Existing observers keep working through the default.
    fn on_tool_result_timed(
        &mut self,
        id: &str,
        name: &str,
        output: &ToolOutput,
        _at: u64,
        _duration: Duration,
    ) {
        self.on_tool_result_id(id, name, output);
    }
    /// A call a `code` script made while `parent` was running, with when it
    /// began (Unix seconds). The parent is the id of the call that ran the
    /// script, so viewers can keep sub-calls under their call.
    fn on_tool_call_nested(&mut self, _parent: &str, id: &str, name: &str, input: &Value, at: u64) {
        self.on_tool_call_timed(id, name, input, at);
    }
    /// `on_tool_call_nested` for its result.
    fn on_tool_result_nested(
        &mut self,
        _parent: &str,
        id: &str,
        name: &str,
        output: &ToolOutput,
        at: u64,
        duration: Duration,
    ) {
        self.on_tool_result_timed(id, name, output, at, duration);
    }
    /// A request is being retried: what streamed since `on_request_start`
    /// is void, so viewers drop the unfinished reply and reasoning before the
    /// next attempt. `attempt` counts from 1 to `max`.
    fn on_retry_start(&mut self, _attempt: u32, _max: u32) {}
    /// Token counts of a request: a finished one, or one that failed
    /// partway (counted as far as its stream got).
    fn on_usage(&mut self, _usage: &Usage) {}
    /// A model request finished (or failed) with its timing: `request` counts
    /// model requests in this turn from 1, `duration_ms` runs from
    /// preparation through all attempts and backoff. `ttft_ms` includes retries up to the final attempt’s first
    /// response bytes when any arrived. `usage` is present when the request
    /// reported token counts.
    fn on_request_end(&mut self, _timing: &RequestTiming) {}
    fn on_metrics(&mut self, _event: Value) {}
    /// How full the context window is now: tokens the next request would
    /// carry (counted by the last response, plus what came since), and the
    /// window's size.
    fn on_context(&mut self, _used: u64, _window: u64) {}
    /// The response broke off and is requested again after `wait`: what
    /// streamed since the last `on_request_start` is void, and output
    /// starts over. `attempt` counts from 1 to `max`.
    fn on_retry(&mut self, _error: &anyhow::Error, _attempt: u32, _max: u32, _wait: Duration) {}
    /// `on_retry` with when the retry was decided, Unix seconds.
    fn on_retry_at(
        &mut self,
        error: &anyhow::Error,
        attempt: u32,
        max: u32,
        wait: Duration,
        _at: u64,
    ) {
        self.on_retry(error, attempt, max, wait);
    }
    /// The conversation is being summarized to make room in the context.
    fn on_compact_start(&mut self) {}
    /// `on_compact_start` with when it began, Unix seconds.
    fn on_compact_start_at(&mut self, _at: u64) {
        self.on_compact_start();
    }
    /// The summary replaced the history: the context went from `before` to
    /// about `after` tokens.
    fn on_compact_end(&mut self, _before: u64, _after: u64) {}
    /// Includes the cost of generating the summary, separate from the next turn.
    fn on_compaction(&mut self, report: &Compaction) {
        self.on_compact_end(report.before, report.after);
    }
    /// `/compact` had nothing to do: nothing came since the last compaction.
    fn on_compact_unneeded(&mut self) {}
    /// A hook has something for the user: its `systemMessage`, what it
    /// blocked, or how it failed.
    fn on_hook(&mut self, _message: &str) {}
    fn on_instructions(&mut self, _message: &str) {}
    /// Empty when no tool is waiting; otherwise the task IDs being awaited.
    fn on_waiting(&mut self, _tasks: &[String]) {}
    /// The model is about to read messages that waited in the inbox:
    /// those [`Inbox::push_message`] gave these ids.
    fn on_delivered(&mut self, _ids: &[u64]) {}
    /// A consultation with the advisor model has started.
    fn on_advisor_start(&mut self, _model: &str) {}
    /// The advisor answered.
    fn on_advisor_result(&mut self, _outcome: &advisor::Outcome) {}
    /// The consultation was refused, as `reason` says; the conversation
    /// goes on without advice.
    fn on_advisor_refused(&mut self, _reason: &str) {}
}

/// A model request's timing, as observed by [`Observer::on_request_end`].
#[derive(Debug, Clone)]
pub struct RequestTiming {
    /// The request's number within this turn, counting from 1.
    pub request: u64,
    pub metrics: Value,
    /// The `provider/model` the request was sent to.
    pub model: String,
    pub at: u64,
    pub duration_ms: u64,
    /// Time from the request starting to the first response bytes, when any
    /// arrived.
    pub ttft_ms: Option<u64>,
    /// Token counts the request reported, when any.
    pub usage: Option<Usage>,
    /// Why the request failed, if it did.
    pub error: Option<String>,
}

impl RequestTiming {
    /// The protocol `request` event for this timing.
    pub fn event(&self) -> Value {
        let mut event = serde_json::to_value(crate::protocol::Request::new(
            self.request,
            &self.model,
            self.at,
            self.duration_ms,
            self.ttft_ms,
            self.usage.as_ref(),
            self.error.as_deref(),
        ))
        .expect("request event serializes");
        event
            .as_object_mut()
            .unwrap()
            .extend(self.metrics.as_object().unwrap().clone());
        if let Some(u) = self.usage
            && let Some(reasoning) = event["reasoning_tokens"].as_u64()
            && let Some(non_reasoning) = u.output_tokens.checked_sub(reasoning)
            && u.output_tokens > 0
        {
            event["non_reasoning_tokens"] = json!(non_reasoning);
            event["non_reasoning_ratio"] = json!(non_reasoning as f64 / u.output_tokens as f64);
        }
        if let Some(u) = self.usage.filter(|u| u.input_tokens > 0) {
            event["cache_hit_ratio"] = json!(u.cache_read_tokens as f64 / u.input_tokens as f64);
        }
        event
    }
}

/// Request configuration after Code Mode fallback and skill filters.
#[derive(Clone)]
struct RequestPrefix {
    system: Arc<str>,
    tools: Arc<[ToolDef]>,
    effort: crate::llm::Effort,
}

/// The last request that went through: what the provider has cached. It
/// outlives changes to the tools and the system prompt, as those only apply
/// from the next turn on; another model starts without it.
struct LastRequest {
    prefix: RequestPrefix,
    head: Option<crate::llm::trace::PromptHead>,
}

pub struct Agent {
    last_request: Option<LastRequest>,
    client: Client,
    tools: ToolRegistry,
    system: Arc<str>,
    messages: Vec<Message>,
    /// Messages removed from the model context by compaction, retained for CLI viewing.
    archived_messages: Vec<Message>,
    active_compaction: Option<Compaction>,
    /// Original tool bodies for replay, keyed by active message and block.
    full_results: HashMap<(usize, usize), Value>,
    /// Session snapshots before this message were considered for trimming.
    /// Kept while the conversation is unloaded, to send the same again.
    trimmed_to: usize,
    /// History length when the running turn started; still set on the next
    /// turn only if the previous one was cancelled (its future dropped).
    turn_start: Option<usize>,
    // The unsent suffix being prepared. Cancellation can interrupt an encoder.
    preparing_input: Option<(usize, usize)>,
    inbox: Arc<Inbox>,
    /// Subagents this conversation started, kept for follow-ups. Their
    /// reports arrive in `inbox`.
    subagents: Arc<Subagents>,
    runtime: Arc<crate::runtime::Runtime>,
    /// Tokens used so far, shared with the subagents.
    usage: Arc<UsageLog>,
    /// The files changed since each prompt, as they were before, shared
    /// with the subagents.
    history: Arc<FileHistory>,
    /// Whether `history` is this conversation's, so its prompts start
    /// checkpoints; a subagent's changes go to its parent's.
    checkpoints: bool,
    /// How the next prompt is listed among the checkpoints, if not as its
    /// text.
    next_prompt: Option<String>,
    /// Whether the running turn is `/init`, which is offered the file tools
    /// directly so it need not reach them through a `code` script.
    init_turn: bool,
    next_skill: Option<(
        Box<crate::extensions::skills::Skill>,
        String,
        crate::subagent::Forks,
    )>,
    /// The model to return to after a skill's own, and what it has cached.
    original_client: Option<(Client, Option<LastRequest>)>,
    started: Option<Outcome>,
    /// The history length after the last response, and the tokens that
    /// response reported for everything up to it; `None` once the history
    /// changed otherwise.
    context: Option<(usize, u64)>,
    /// Whether a compaction in the running turn took in its prompt.
    turn_compacted: bool,
    hooks: Hooks,
    /// Why the next request starts a session for the SessionStart hooks
    /// (`startup`, `clear`, `resume`, `compact`), if it does; for a
    /// subagent, `startup` runs the SubagentStart hooks.
    session_start: Option<&'static str>,
    /// Whether SessionStart hooks ran for this conversation, so SessionEnd
    /// hooks run when it ends.
    in_session: bool,
    /// Whether a session's first request carries a snapshot of the git
    /// repository (`prompt::git_status`): the frontends' conversations, not
    /// subagents.
    git_status: bool,
    /// Compacts as if the context window were at most this big.
    compact_window: Option<u64>,
    max_turns: Option<u32>,
    /// Called after each round of tool calls.
    on_round: Option<(usize, OnRound)>,
    pub(crate) color: Option<String>,
    /// Which tool calls run, ask or are refused; shared with the subagents.
    permissions: Arc<Permissions>,
    /// The permission mode the model was last told about, if any.
    told_mode: Option<Mode>,
    /// Whether the agent allows advice.
    advisor_permitted: bool,
    /// Whether this conversation defers tools behind `tool_search`, once
    /// decided (see `deferred`).
    tool_search: Option<bool>,
    /// A model chosen while a turn ran, switched to when the next one
    /// starts: a turn's requests stay on one model.
    switch_to: Arc<Mutex<Option<Client>>>,
    /// Where the conversation is saved after each round of tool calls, if
    /// it is: a crash then loses at most the round under way.
    autosave: Option<crate::session::Autosave>,
    /// Number of active `messages` already persisted unchanged via `autosave`.
    saved_prefix: usize,
    /// Bumped when saved history is rewritten, so incremental subagent
    /// persistence knows its stable prefix can no longer be trusted.
    history_epoch: u64,
    /// The results of the running round's calls that have finished, by
    /// call id: if the turn is interrupted, the model gets these rather
    /// than hear that calls whose effects are done never ran.
    finished: Mutex<HashMap<String, Value>>,
    /// Only text the user actually saw, never incomplete tool JSON or thinking.
    streaming: Mutex<Option<String>>,
    /// Model requests made in this turn, for [`RequestTiming::request`].
    request_count: Arc<AtomicU64>,
    /// Read-only file calls already answered in this turn, by tool and
    /// canonical input: an identical repeat is answered from the result
    /// instead of running again. Cleared at every turn start and whenever a
    /// call changes anything.
    read_cache: Mutex<HashMap<String, CachedCall>>,
}

/// A read-only tool result already returned in this turn, reused when the
/// exact same call is made again while nothing has changed.
struct CachedCall {
    result_id: String,
    output: ToolOutput,
}

/// Tools whose results depend only on the files they read: an identical call
/// is answered from the turn's cache until something changes. Tools such as
/// `bash_output`, `wait_tasks` or `ask_user_question` are read-only too,
/// but consuming or time-dependent, so they are not here.
const CACHEABLE_READ_TOOLS: [&str; 3] = ["read", "glob", "grep"];

/// Whether a call can be answered from the turn's cache: one of the file
/// readers, with no hook that could change what it does. Any tool hook may
/// alter files or results, so none are cached while one is configured.
fn cacheable_read_call(tools: &ToolRegistry, hooks: &Hooks, name: &str) -> bool {
    CACHEABLE_READ_TOOLS.contains(&name)
        && tools.get(name).is_some_and(|tool| tool.read_only())
        && !hooks.has(Event::PreToolUse)
        && !hooks.has(Event::PostToolUse)
        && !hooks.has(Event::PostToolUseFailure)
        && !hooks.has(Event::PostToolBatch)
}

/// JSON with object keys sorted, so parameter order doesn't matter in a key.
fn canonical_value(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        Value::String(key.clone()),
                        canonical_value(&map[key])
                    )
                })
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_value)
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

/// Canonical `name + input` key for a call's cache entry.
fn read_cache_key(name: &str, input: &Value) -> String {
    format!("{name}\0{}", canonical_value(input))
}

/// The note appended to a reused read result, naming its original.
fn reuse_note(result_id: &str) -> String {
    format!("Same as result {result_id} above, not re-executed.")
}

/// The content of a reused result: the cached content plus the note.
fn with_reuse_note(content: &Value, result_id: &str) -> Value {
    let note = reuse_note(result_id);
    match content {
        Value::String(text) if text.is_empty() => Value::String(note),
        Value::String(text) => Value::String(format!("{text}\n\n{note}")),
        Value::Array(blocks) => {
            let mut blocks = blocks.clone();
            blocks.push(json!({"type": "text", "text": note}));
            Value::Array(blocks)
        }
        Value::Null => Value::String(note),
        other => Value::String(format!("{other}\n\n{note}")),
    }
}

/// What an observer is shown for a cached result: the original output with
/// the reuse note.
fn reused_output(cached: &CachedCall) -> ToolOutput {
    let note = reuse_note(&cached.result_id);
    let mut output = cached.output.clone();
    if output.content.is_empty() {
        output.content = note;
    } else {
        output.content.push('\n');
        output.content.push('\n');
        output.content.push_str(&note);
    }
    output.value = None;
    output.notes = None;
    output.change = None;
    output
}

/// Reconstructs a `ToolOutput` from a `tool_result` block's `content`
/// and `is_error`, for the observer and the cache.
fn tool_output_from_result(content: &Value, is_error: bool) -> ToolOutput {
    let mut output = if is_error {
        ToolOutput::error("")
    } else {
        ToolOutput::ok("")
    };
    match content {
        Value::String(text) => output.content = text.clone(),
        Value::Array(blocks) => {
            let texts: Vec<&str> = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
            output.content = texts.join("\n");
            output.images = blocks
                .iter()
                .filter(|b| b["type"] != "text")
                .cloned()
                .collect();
        }
        _ => {}
    }
    output
}

/// Where a repeated read-only call's answer comes from.
enum ReuseSource {
    /// A result cached from an earlier round this turn.
    Cached,
    /// The result of an identical call earlier in the same batch, which runs
    /// concurrently: its index among the fresh calls.
    InBatch(usize),
}

/// One call in a round, and whether its result is reused.
struct RoundCall {
    call: Value,
    fresh_index: Option<usize>,
    reuse: Option<ReuseSource>,
}

impl Agent {
    /// Runs `calls`, the `tool_use` blocks of one response, answering exact
    /// repeats of read-only file calls (`read`, `glob`, `grep`) from a
    /// result already returned this turn instead of running them again.
    /// Everything else runs as `run_calls` does. A result that changes
    /// anything clears the cache, as does a new user message.
    async fn run_cached_calls(
        &self,
        calls: &[Value],
        invalid: &HashMap<String, String>,
        observer: &mut dyn Observer,
    ) -> (Vec<Value>, bool, calls::Activity) {
        // Normalize first, as `run_calls` does, so `file_path` and `path`
        // name the same call.
        let normalized: Vec<Value> = calls
            .iter()
            .cloned()
            .map(|mut call| {
                let name = call["name"].as_str().unwrap_or("").to_string();
                self.tools.normalize_input(&name, &mut call["input"]);
                call
            })
            .collect();
        let mut round: Vec<RoundCall> = Vec::with_capacity(normalized.len());
        let mut fresh_calls: Vec<Value> = Vec::new();
        let mut batch_first: HashMap<String, usize> = HashMap::new();
        {
            let cache = self.read_cache.lock().unwrap();
            for call in normalized {
                let id = call["id"].as_str().unwrap_or("");
                let name = call["name"].as_str().unwrap_or("");
                let cacheable = !invalid.contains_key(id)
                    && cacheable_read_call(&self.tools, &self.hooks, name);
                let key = read_cache_key(name, &call["input"]);
                if cacheable && cache.contains_key(&key) {
                    round.push(RoundCall {
                        call,
                        fresh_index: None,
                        reuse: Some(ReuseSource::Cached),
                    });
                    continue;
                }
                if cacheable && let Some(&first) = batch_first.get(&key) {
                    round.push(RoundCall {
                        call,
                        fresh_index: None,
                        reuse: Some(ReuseSource::InBatch(first)),
                    });
                    continue;
                }
                let index = fresh_calls.len();
                if cacheable {
                    batch_first.insert(key, index);
                }
                fresh_calls.push(call.clone());
                round.push(RoundCall {
                    call,
                    fresh_index: Some(index),
                    reuse: None,
                });
            }
        }
        let (fresh_results, halted, mut activity) = if fresh_calls.is_empty() {
            (Vec::new(), false, calls::Activity::default())
        } else {
            self.run_calls(&fresh_calls, invalid, observer).await
        };
        activity.read_cache_misses = batch_first.len();
        // Remember what fresh read calls returned, so a later round reuses
        // it; any change makes earlier reads stale.
        {
            let mut cache = self.read_cache.lock().unwrap();
            for item in &round {
                let Some(index) = item.fresh_index else {
                    continue;
                };
                let name = item.call["name"].as_str().unwrap_or("");
                let result = &fresh_results[index];
                if result["type"] != "tool_result"
                    || result["is_error"] == true
                    || !cacheable_read_call(&self.tools, &self.hooks, name)
                {
                    continue;
                }
                let output =
                    tool_output_from_result(&result["content"], result["is_error"] == true);
                if !output.images.is_empty()
                    || !output.references.is_empty()
                    || output.change.is_some()
                {
                    continue;
                }
                cache.insert(
                    read_cache_key(name, &item.call["input"]),
                    CachedCall {
                        result_id: item.call["id"].as_str().unwrap_or("").to_string(),
                        output,
                    },
                );
            }
            // Any call that could have changed files (an edit, write, bash,
            // script, subagent...) makes earlier reads stale.
            if activity.changed || activity.other {
                cache.clear();
            }
        }
        let mut results = Vec::with_capacity(round.len());
        for item in &round {
            if let Some(index) = item.fresh_index {
                results.push(fresh_results[index].clone());
                continue;
            }
            let name = item.call["name"].as_str().unwrap_or("");
            let call_id = item.call["id"].as_str().unwrap_or("");
            enum Answer {
                Cached(Value, bool, ToolOutput),
                Missing,
                InBatch(usize),
            }
            let answer = match item.reuse {
                Some(ReuseSource::Cached) => {
                    let cache = self.read_cache.lock().unwrap();
                    let key = read_cache_key(name, &item.call["input"]);
                    cache.get(&key).map_or(Answer::Missing, |entry| {
                        let output = reused_output(entry);
                        let content = output.to_result_content();
                        Answer::Cached(content, entry.output.is_error, output)
                    })
                }
                Some(ReuseSource::InBatch(first)) => Answer::InBatch(first),
                None => Answer::Missing,
            };
            let (content, is_error, output) = match answer {
                Answer::Cached(content, is_error, output) => {
                    activity.read_cache_hits += 1;
                    (content, is_error, output)
                }
                Answer::Missing => {
                    // Only if the cache was cleared concurrently; run the call
                    // rather than invent a result.
                    let ran = self
                        .run_calls(std::slice::from_ref(&item.call), invalid, observer)
                        .await;
                    results.extend(ran.0);
                    continue;
                }
                Answer::InBatch(first) => {
                    activity.batch_reuses += 1;
                    let result = &fresh_results[first];
                    let first_id = round
                        .iter()
                        .find(|r| r.fresh_index == Some(first))
                        .and_then(|r| r.call["id"].as_str())
                        .unwrap_or("");
                    let is_error = result["is_error"] == true;
                    let content = with_reuse_note(&result["content"], first_id);
                    let output = tool_output_from_result(&content, is_error);
                    (content, is_error, output)
                }
            };
            let at = crate::protocol::unix_now();
            observer.on_tool_call_timed(call_id, name, &item.call["input"], at);
            observer.on_tool_result_timed(call_id, name, &output, at, Duration::ZERO);
            results.push(json!({
                "type": "tool_result",
                "tool_use_id": item.call["id"],
                "content": content,
                "is_error": is_error,
            }));
        }
        (results, halted, activity)
    }
}

struct Attempt<'a> {
    hooks: &'a Hooks,
    model: &'a str,
    streaming: &'a Mutex<Option<String>>,
    notices: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl crate::llm::Attempts for Attempt<'_> {
    async fn before(&self) {
        *self.streaming.lock().unwrap() = Some(String::new());
        let outcome = self
            .hooks
            .run(Event::PreModelRequest, &[], json!({}), self.model)
            .await;
        self.notices.lock().unwrap().extend(outcome.notices);
    }

    async fn after(&self, result: &Result<Response>) {
        if result.is_err() {
            self.streaming.lock().unwrap().take();
        }
        let fields = json!({
            "status": if result.is_ok() { "completed" } else { "failed" },
            "error": result.as_ref().err().map(crate::llm::retry_reason),
            "token_usage": result.as_ref().ok().and_then(|r| r.usage),
        });
        let outcome = self
            .hooks
            .run(Event::PostModelRequest, &[], fields, self.model)
            .await;
        self.notices.lock().unwrap().extend(outcome.notices);
        self.streaming.lock().unwrap().take();
    }
}

impl Agent {
    pub fn new(client: Client, mut tools: ToolRegistry, system: impl Into<String>) -> Self {
        let advisor_permitted = tools.get(advisor::TOOL_NAME).is_some();
        if advisor_permitted && client.advisor_client().is_err() {
            tools.retain(|t| t.name() != advisor::TOOL_NAME);
        }
        tools.set_multimodal(client.multimodal());
        let inbox = Arc::new(Inbox::default());
        let usage = Arc::new(UsageLog::default());
        let history = Arc::new(FileHistory::default());
        let permissions = Arc::new(Permissions::default());
        let mut hooks = Hooks::default();
        hooks.set_tools(&tools);
        hooks.set_client(client.clone());
        hooks.set_inbox(inbox.clone());
        hooks.set_permissions(permissions.clone());
        let runtime = crate::runtime::Runtime::new(inbox.clone());
        let subagents = Arc::new(Subagents::new(
            inbox.clone(),
            usage.clone(),
            history.clone(),
            hooks.clone(),
        ));
        Self {
            last_request: None,
            client,
            tools,
            system: system.into().into(),
            messages: Vec::new(),
            archived_messages: Vec::new(),
            active_compaction: None,
            full_results: HashMap::new(),
            trimmed_to: 0,
            turn_start: None,
            preparing_input: None,
            inbox,
            subagents,
            runtime,
            usage,
            history,
            checkpoints: true,
            next_prompt: None,
            init_turn: false,
            next_skill: None,
            original_client: None,
            started: None,
            context: None,
            turn_compacted: false,
            hooks,
            session_start: Some("startup"),
            in_session: false,
            git_status: false,
            compact_window: None,
            max_turns: None,
            on_round: None,
            color: None,
            permissions,
            told_mode: None,
            advisor_permitted,
            tool_search: None,
            switch_to: Arc::default(),
            autosave: None,
            saved_prefix: 0,
            history_epoch: 0,
            finished: Mutex::default(),
            streaming: Mutex::default(),
            read_cache: Mutex::default(),
            request_count: Arc::default(),
        }
    }

    /// Which tool calls run, ask the user or are refused.
    pub fn permissions(&self) -> &Arc<Permissions> {
        &self.permissions
    }

    /// What to tell the model about a change to or from plan mode, once per
    /// change.
    fn mode_notice(&mut self) -> Option<&'static str> {
        let mode = self.permissions.mode();
        let was = self.told_mode.replace(mode);
        if was == Some(mode) || self.hooks.is_subagent() {
            return None;
        }
        match mode {
            Mode::Plan => Some(PLAN_ON),
            _ => (was == Some(Mode::Plan)).then_some(PLAN_OFF),
        }
    }

    /// The context window the conversation is compacted to fit: the
    /// model's, or a smaller one set with [`Agent::set_compact_window`].
    pub fn context_window(&self) -> u64 {
        self.client
            .context_window()
            .min(self.compact_window.unwrap_or(u64::MAX))
    }

    /// Only named agents can opt into a lower request budget.
    pub fn set_profile(&mut self, def: &crate::subagent::AgentDef) {
        self.set_compact_window(def.compact_window);
        self.max_turns = def.profile.max_turns;
        self.color.clone_from(&def.profile.color);
    }

    pub fn set_compact_window(&mut self, window: Option<u64>) {
        self.compact_window = window;
    }

    /// Answers `question` from the conversation so far without adding
    /// either to it (`/btw`): one request with the same system prompt and
    /// tools, so it reads the prompt cache, its text streamed to `on_text`.
    pub async fn side_question(
        &mut self,
        question: &str,
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<String> {
        self.settle();
        let auxiliary = self.auxiliary(None);
        let asked = format!("{SIDE_QUESTION}\n\n{question}");
        let request = compact::with_instruction(&self.messages, asked);
        let (log, model) = (&self.usage, self.client.spec());
        let mut on_event = |event: StreamEvent| match event {
            StreamEvent::TextDelta(text) => on_text(text),
            StreamEvent::PartialUsage(usage) => log.record(model, &usage),
            _ => {}
        };
        let client = self.prefix_client(&auxiliary);
        let response = client
            .create(&auxiliary.system, &auxiliary.tools, &request, &mut on_event)
            .await?;
        if let Some(usage) = &response.usage {
            self.usage.record(self.client.spec(), usage);
        }
        let answer: String = response
            .content
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        if answer.trim().is_empty() {
            bail!(
                "the model gave no answer{}",
                if response.stop_reason.as_deref() == Some("tool_use") {
                    " (it tried to use a tool)"
                } else {
                    ""
                }
            );
        }
        Ok(answer)
    }

    /// Starts a fork's conversation with `messages`, its parent's, whose
    /// last message has calls without results: `results` answer them in
    /// the fork's first message, ahead of its prompt.
    pub fn fork_from(&mut self, messages: Vec<Message>, results: Vec<Value>) {
        self.last_request = None;
        self.active_compaction = None;
        self.full_results.clear();
        self.trimmed_to = 0;
        self.messages = messages;
        self.mark_history_rewritten();
        self.inbox.push_blocks(results, false);
    }

    /// The `provider/model` in use.
    pub fn model(&self) -> &str {
        self.client.spec()
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Switches models; the conversation continues on the new one.
    pub fn set_client(&mut self, client: Client) {
        if client.spec() != self.client.spec() {
            self.last_request = None;
        }
        let multimodal = client.multimodal();
        self.hooks.set_client(client.clone());
        self.client = client;
        if self.advisor_permitted {
            let enabled = self.client.advisor_client().is_ok();
            if enabled != self.tools.get(advisor::TOOL_NAME).is_some() {
                if enabled {
                    self.tools.register(AdvisorTool);
                    self.tools.renew_code();
                } else {
                    self.tools.retain(|t| t.name() != advisor::TOOL_NAME);
                }
                self.hooks.set_tools(&self.tools);
                self.last_request = None;
            }
        }
        self.tools.set_multimodal(multimodal);
    }

    /// Where a model chosen while a turn runs waits for the next turn.
    pub fn switch_to(&self) -> &Arc<Mutex<Option<Client>>> {
        &self.switch_to
    }

    /// Switches to the model waiting in [`Agent::switch_to`], if any.
    pub fn switch_now(&mut self) {
        let next = self.switch_to.lock().unwrap().take();
        if let Some(client) = next {
            self.set_client(client);
        }
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// Replaces the tool set, e.g. after the providers were reloaded.
    pub fn set_tools(&mut self, mut tools: ToolRegistry) {
        self.advisor_permitted = tools.get(advisor::TOOL_NAME).is_some();
        if self.advisor_permitted && self.client.advisor_client().is_err() {
            tools.retain(|t| t.name() != advisor::TOOL_NAME);
        }
        self.hooks.set_tools(&tools);
        self.subagents.set_hooks(self.hooks.clone());
        self.tools = tools;
        // The model hears of any change to the deferred tools with the next prompt.
        if self.tool_search.is_some() {
            self.sync_tool_search(&[]);
        }
    }

    /// The system prompt requests from this conversation carry.
    pub fn system(&self) -> &str {
        &self.system
    }

    /// Replaces the system prompt, for a new conversation.
    pub fn set_system(&mut self, system: String) {
        self.system = system.into();
    }

    pub fn inbox(&self) -> &Arc<Inbox> {
        &self.inbox
    }

    pub fn subagents(&self) -> &Arc<Subagents> {
        &self.subagents
    }

    pub fn shells(&self) -> &Arc<Shells> {
        &self.runtime.shells
    }

    pub fn runtime(&self) -> &Arc<crate::runtime::Runtime> {
        &self.runtime
    }

    /// The hooks this conversation runs.
    pub fn hooks(&self) -> &Hooks {
        &self.hooks
    }

    /// Runs `hooks` instead, e.g. a subagent's; its subagents get them too.
    /// A subagent's hooks bring its parent's permissions.
    pub fn set_hooks(&mut self, mut hooks: Hooks) {
        match hooks.permissions() {
            Some(permissions) => self.permissions = permissions.clone(),
            None => hooks.set_permissions(self.permissions.clone()),
        }
        hooks.set_tools(&self.tools);
        hooks.set_client(self.client.clone());
        hooks.set_inbox(self.inbox.clone());
        self.subagents.set_hooks(hooks.clone());
        self.hooks = hooks;
    }

    /// The tokens this conversation and its subagents used so far.
    pub fn usage(&self) -> &Arc<UsageLog> {
        &self.usage
    }

    /// Counts this agent's requests in `log` too, as a subagent's are in
    /// its parent's.
    pub fn set_usage(&mut self, log: Arc<UsageLog>) {
        self.usage = log;
    }

    /// A saved history changed shape (rewrite, truncate, restore), so
    /// incremental persistence must restart from a full save.
    fn mark_history_rewritten(&mut self) {
        self.saved_prefix = 0;
        self.history_epoch = self.history_epoch.wrapping_add(1);
    }

    /// Saves the conversation through `autosave` after each round of tool
    /// calls in a turn; the frontend still saves it when the turn ends.
    /// Its subagents are saved with it.
    pub fn set_autosave(&mut self, autosave: Option<crate::session::Autosave>) {
        self.subagents.set_store(autosave.clone());
        self.autosave = autosave;
        self.mark_history_rewritten();
    }

    /// Has `hook` called after each round of tool calls, e.g. to save a
    /// subagent's conversation.
    pub(crate) fn set_on_round(&mut self, position: usize, hook: OnRound) {
        self.on_round = Some((position, hook));
    }

    /// Saves the conversation, valid as it is between rounds, and its
    /// checkpoints. A failed incremental write forces a full retry next round.
    fn save_round(&mut self, observer: &mut dyn Observer) {
        if let Err(error) = self.save_messages(false) {
            self.mark_history_rewritten();
            observer.on_hook(&format!(
                "Conversation autosave failed. Will retry a full save: {error:#}"
            ));
        } else if self.autosave.is_some() {
            self.saved_prefix = self.messages.len();
            self.subagents.sync();
            if self.checkpoints {
                let _ = self.history.save();
            }
        }
    }

    // Persist a valid, fully paired recovery snapshot before any tool can
    // start. Completed calls replace their own placeholder on load. The live
    // conversation and the request cache never see the temporary message.
    fn checkpoint_calls(&mut self, calls: &[Value]) -> Result<()> {
        if !self.runtime.manager().persistent() || calls.is_empty() {
            return Ok(());
        }
        let results = calls
            .iter()
            .map(|call| {
                json!({
                    "type": "tool_result", "tool_use_id": call["id"], "is_error": true,
                    "content": MISSING_RESULT
                })
            })
            .collect();
        self.messages.push(Message::user(results));
        let saved = self.save_messages(true);
        self.messages.pop();
        if let Err(error) = saved {
            self.mark_history_rewritten();
            bail!("Could not checkpoint tool calls before execution: {error:#}");
        }
        Ok(())
    }

    fn save_messages(&self, checkpoint: bool) -> Result<()> {
        if let Some((_, hook)) = &self.on_round {
            hook(self, checkpoint)?;
        }
        let Some(autosave) = &self.autosave else {
            return Ok(());
        };
        autosave.seed_setup(
            &self.system,
            self.tools.names().map(str::to_owned).collect(),
            self.client
                .effort_override()
                .map(|e| e.as_str().to_string()),
        );
        autosave.received(self.inbox.take_receipts());
        if autosave.supports_incremental() && self.saved_prefix > 0 {
            let active_from = self.saved_prefix.saturating_sub(1).min(self.messages.len());
            let tail = self.conversation_tail(active_from);
            let global_from = self.archived_messages.len() + active_from;
            let total = self.archived_messages.len() + self.messages.len();
            autosave.save_from(&tail, global_from, total, self.client.spec())
        } else {
            autosave.save(&self.conversation(), self.client.spec())
        }
    }

    /// The checkpoints of this conversation's prompts.
    pub fn file_history(&self) -> &Arc<FileHistory> {
        &self.history
    }

    /// Keeps the files this agent changes in `history`, a parent's; its
    /// own prompts start no checkpoints there.
    pub fn set_file_history(&mut self, history: Arc<FileHistory>) {
        self.history = history;
        self.checkpoints = false;
    }

    /// Lists the next prompt among the checkpoints as `text`, e.g. the
    /// `/command` it was made from, rather than as the prompt itself; the
    /// UserPromptSubmit hooks get it too.
    pub fn set_prompt_label(&mut self, text: &str) {
        self.next_prompt = Some(text.to_string());
    }

    /// About how many tokens the next request would take of the context
    /// window.
    pub fn context_tokens(&self) -> u64 {
        if let Some((len, _)) = self.context
            && len <= self.messages.len()
        {
            return self.context_size(&[]);
        }
        self.context_size(&self.initial_tools().0)
    }

    /// Forgets the conversation, stopping its subagents and background
    /// commands.
    pub fn clear(&mut self) {
        self.last_request = None;
        self.subagents.reset();
        self.runtime.shells.reset();
        self.inbox.clear();
        self.messages.clear();
        self.archived_messages.clear();
        self.active_compaction = None;
        self.full_results.clear();
        self.trimmed_to = 0;
        self.read_cache.get_mut().unwrap().clear();
        self.mark_history_rewritten();
        if let Some(files) = self.tools.files() {
            files.retain(&[]);
        }
        self.turn_start = None;
        self.context = None;
        self.told_mode = None;
        self.tool_search = None;
        self.tools.renew_code();
        self.started = None;
        self.session_start = Some("clear");
        if self.checkpoints {
            self.history.clear();
        }
    }

    /// The conversation so far.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    // Publish input to history before yielding, including on cancellation.
    // A steering message may extend an existing tool result message. Never
    // re-encode any block that was already present at the delivery boundary.
    async fn prepare_input_from(&mut self, start: usize, offset: usize) {
        for index in start..self.messages.len() {
            let first = if index == start { offset } else { 0 };
            self.preparing_input = Some((index, first));
            crate::tools::media::prepare(&mut self.messages[index].content[first..], true).await;
        }
        self.preparing_input = None;
    }

    /// Keeps messages that a cancelled request never read in the history;
    /// returns their ids. Called after the cancelled future releases the
    /// agent, before saving.
    pub fn preserve_pending_input(&mut self) -> Vec<u64> {
        let arrived = self.inbox.take_messages();
        for mut content in arrived.messages {
            crate::tools::media::prepare_pending(&mut content);
            self.messages.push(Message::user(content));
            self.context = None;
        }
        arrived.ids
    }

    /// The full conversation for viewing, including turns removed from model context by compaction.
    pub fn conversation(&self) -> Vec<Message> {
        let mut all: Vec<_> = self
            .archived_messages
            .iter()
            .chain(&self.messages)
            .cloned()
            .collect();
        if let Some(report) = &self.active_compaction {
            report.attach(&mut all[self.archived_messages.len()..]);
        }
        for (&(m, b), body) in &self.full_results {
            all[self.archived_messages.len() + m].content[b]["content"] = body.clone();
        }
        all
    }

    fn conversation_tail(&self, active_from: usize) -> Vec<Message> {
        let mut tail = self.messages[active_from..].to_vec();
        if active_from == 0
            && let Some(report) = &self.active_compaction
        {
            report.attach(&mut tail);
        }
        for (&(m, b), body) in &self.full_results {
            if m >= active_from {
                tail[m - active_from].content[b]["content"] = body.clone();
            }
        }
        tail
    }

    /// The conversation from a full-history index, including archived
    /// messages when `from` reaches them. Used by incremental subagent saves.
    fn conversation_from(&self, from: usize) -> Vec<Message> {
        let archived = self.archived_messages.len();
        let total = archived + self.messages.len();
        let from = from.min(total);
        let mut tail = Vec::with_capacity(total - from);
        if from < archived {
            tail.extend(self.archived_messages[from..].iter().cloned());
        }
        let active_from = from.saturating_sub(archived);
        tail.extend(self.conversation_tail(active_from));
        tail
    }

    /// Replaces the conversation with a saved one. Subagents it mentions
    /// are gone; the current ones are stopped.
    pub fn restore(&mut self, messages: Vec<Message>) {
        self.clear();
        self.reload(messages);
        self.started = None;
        self.session_start = Some("resume");
        self.read_cache.get_mut().unwrap().clear();
    }

    /// Drops the conversation from memory once it has been saved, keeping the
    /// agent's tools, client, hooks, subagents and file history. Also keep what
    /// the last request carried besides the messages, so that a desktop
    /// /compact on this same live task still reads the cache.
    pub fn unload(&mut self) {
        self.preparing_input = None;
        self.messages.clear();
        self.messages.shrink_to_fit();
        self.archived_messages.clear();
        self.archived_messages.shrink_to_fit();
        self.active_compaction = None;
        self.full_results.clear();
        self.turn_start = None;
        self.context = None;
        self.started = None;
        self.mark_history_rewritten();
        self.read_cache.get_mut().unwrap().clear();
        self.finished.lock().unwrap().clear();
        self.streaming.lock().unwrap().take();
    }

    /// Restores a saved conversation into an agent whose conversation was
    /// unloaded, without resetting its live subagents, shells or history.
    pub fn reload(&mut self, mut messages: Vec<Message>) {
        self.messages.clear();
        self.archived_messages.clear();
        self.active_compaction = None;
        self.full_results.clear();
        // A saved viewing history can include turns from before compaction.
        // Keep them visible, but only send the most recent compacted context
        // (and its subsequent turns) to the model after resume.
        if let Some(start) = messages.iter().rposition(is_compacted) {
            self.active_compaction = Compaction::extract(&mut messages[start]);
            self.archived_messages.extend(messages.drain(..start));
        }
        // The replay contains original outputs. Reapply the same append-only
        // duplicate folding so resuming does not expand a cached reference.
        self.messages.reserve(messages.len());
        for message in messages {
            let user = message.role == "user";
            self.messages.push(message);
            if user {
                self.fold_repeated_results(false);
            }
        }
        self.trim_snapshots_again();
        self.preparing_input = None;
        self.turn_start = None;
        self.context = None;
        self.mark_history_rewritten();
    }

    /// Takes the conversation back to just before the prompt whose
    /// checkpoint is at `message`, and returns that prompt. The code stays
    /// as it is (see [`FileHistory::changes`]); the model must read files
    /// again before changing them.
    pub fn rewind(&mut self, message: usize) -> Option<String> {
        self.settle();
        let checkpoint = self
            .history
            .checkpoints()
            .into_iter()
            .find(|c| c.message == message)?;
        self.messages.truncate(message);
        self.full_results.retain(|&(m, _), _| m < message);
        self.read_cache.get_mut().unwrap().clear();
        self.history.truncate(message);
        self.mark_history_rewritten();
        self.context = None;
        if let Some(files) = self.tools.files() {
            files.retain(&[]);
        }
        Some(checkpoint.prompt)
    }

    /// Repairs the history after a cancelled turn now, rather than when the
    /// next turn starts, e.g. before saving it.
    pub fn settle(&mut self) {
        self.preparing_input = None;
        if self.turn_start.take().is_some() {
            self.repair_after_interrupt();
        }
        self.restore_client();
    }

    /// Returns to the conversation's model after a skill used its own.
    fn restore_client(&mut self) {
        if let Some((client, last)) = self.original_client.take() {
            self.set_client(client);
            if self.last_request.is_none() {
                self.last_request = last;
            }
        }
    }

    /// Frontends call this after dropping a cancelled future. Report it
    /// before a new turn can reuse this conversation and its hook state.
    pub async fn finish_cancelled(&mut self) {
        if let Some((start, first)) = self.preparing_input {
            self.prepare_input_from(start, first).await;
        }
        if self.turn_start.is_some() {
            let hooks = self.hooks.clone();
            let model = self.client.spec().to_string();
            let active = self.streaming.lock().unwrap().is_some();
            self.settle();
            if active {
                let fields = json!({"status": "cancelled", "error": null, "token_usage": null});
                hooks
                    .run(Event::PostModelRequest, &[], fields, &model)
                    .await;
            }
            if !hooks.is_subagent() {
                hooks
                    .run(
                        Event::Interrupt,
                        &[],
                        json!({"reason": "interrupted"}),
                        &model,
                    )
                    .await;
            }
        } else {
            self.settle();
        }
    }

    /// Delay expansion until the frontend can answer approval requests,
    /// after SessionStart and UserPromptSubmit, in the current worktree.
    pub fn queue_skill(
        &mut self,
        skill: Box<crate::extensions::skills::Skill>,
        args: String,
        forks: crate::subagent::Forks,
    ) {
        self.next_skill = Some((skill, args, forks));
    }

    /// A position that survives compaction during a CLI or subagent run.
    pub fn conversation_len(&self) -> usize {
        self.archived_messages.len() + self.messages.len()
    }

    /// Last active assistant text since a position from conversation_len().
    pub fn last_text(&self, since: usize) -> String {
        let since = since.saturating_sub(self.archived_messages.len());
        let written = self.messages.get(since..).unwrap_or_default();
        let Some(last) = written.iter().rev().find(|m| m.role == "assistant") else {
            return String::new();
        };
        let texts: Vec<&str> = last
            .content
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        texts.concat()
    }

    /// A user-directed turn may temporarily narrow the browser set or opt
    /// into Chrome. Restore the original registry even if the task is aborted.
    pub async fn run_turn_with_tools(
        &mut self,
        tools: ToolRegistry,
        content: Vec<Value>,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        self.run_scoped_turn(Some(tools), content, observer).await
    }

    /// Runs one user turn to completion. `content` is the user message's
    /// content blocks (the prompt plus any attachments); what waits in the
    /// inbox goes first. Empty `content` runs a turn for the inbox alone,
    /// and does nothing if that is empty too. The history only ever grows
    /// by appending, so earlier turns (and their thinking blocks) stay
    /// intact, except that a compaction replaces it when the context fills
    /// up (see `compact`).
    pub async fn run_turn(
        &mut self,
        content: Vec<Value>,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        self.run_scoped_turn(None, content, observer).await
    }

    async fn run_scoped_turn(
        &mut self,
        registry: Option<ToolRegistry>,
        content: Vec<Value>,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        use crate::prompt::instructions::Instructions;
        let init = self
            .next_prompt
            .as_deref()
            .is_some_and(crate::prompt::is_init);
        let prior = Instructions::current();
        self.refresh_instructions(&prior);
        if !prior.issues.is_empty() {
            observer.on_instructions(&prior.issues.join("\n"));
        }
        let result = if let Some(mut tools) = registry {
            struct Restore<'a>(&'a mut Agent, ToolRegistry);
            impl Drop for Restore<'_> {
                fn drop(&mut self) {
                    let mut tools = std::mem::take(&mut self.1);
                    tools.set_multimodal(self.0.client.multimodal());
                    self.0.set_tools(tools);
                }
            }

            tools.set_multimodal(self.client.multimodal());
            let original = std::mem::take(&mut self.tools);
            let guard = Restore(self, original);
            guard.0.set_tools(tools);
            guard.0.run_prepared_turn(content, observer).await
        } else {
            self.run_prepared_turn(content, observer).await
        };
        self.init_turn = false;
        if init {
            let current = Instructions::current();
            if self.refresh_instructions(&current) && self.autosave.is_some() {
                self.save_round(observer);
            }
            if result.is_ok() {
                if let Some(issue) = current.init_issue() {
                    observer.on_instructions(issue);
                }
            }
        }
        result
    }

    fn refresh_instructions(&mut self, notes: &crate::prompt::instructions::Instructions) -> bool {
        if let Some(system) = notes.refresh(&self.system) {
            if let Some(store) = &self.autosave {
                store.refresh_instructions(&system);
            }
            self.set_system(system);
            return true;
        }
        false
    }

    async fn run_prepared_turn(
        &mut self,
        content: Vec<Value>,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        self.finish_cancelled().await;
        self.hooks.start_turn();
        self.switch_now();
        let next = self.next_skill.take();
        if let Some((skill, _, _)) = &next
            && skill.fork.is_none()
            && let Some(model) = &skill.options.model
        {
            let client = self.client.switch(model)?;
            let last = match client.spec() == self.client.spec() {
                true => None,
                false => self.last_request.take(),
            };
            self.original_client = Some((self.client.clone(), last));
            self.set_client(client);
        }
        let client = self.client.clone();
        let files = self.tools.files().cloned().unwrap_or_default();
        let hooks = self.hooks.clone();
        let permissions = self.permissions.clone();
        let label = hooks.subagent_label();
        let turn = Box::pin(self.turn(content, observer, next));
        let result = crate::extensions::skills::scope(
            hooks,
            &client,
            files,
            crate::security::permissions::scope(permissions, label, turn),
        )
        .await;
        self.restore_client();
        result
    }

    async fn turn(
        &mut self,
        mut content: Vec<Value>,
        observer: &mut dyn Observer,
        next: Option<(
            Box<crate::extensions::skills::Skill>,
            String,
            crate::subagent::Forks,
        )>,
    ) -> Result<()> {
        // What the user typed: hooks see a `/command` before it was expanded.
        let typed = self
            .next_prompt
            .take()
            .unwrap_or_else(|| prompt_text(&content));
        // `/init` is offered the file tools directly rather than through a
        // `code` script (see `initial_tools`).
        self.init_turn = crate::prompt::is_init(&typed);
        let prompt = (!content.is_empty()).then(|| typed.clone());
        // What the user sends notes the time; tool results don't. It is kept
        // in the history and the system prompt stays as it was, so the
        // cached prefix of the conversation still applies.
        let stamp = prompt.as_ref().and_then(|_| crate::prompt::timestamp()).map(|now| {
            json!({"type": "text", "text": format!("{TIMESTAMP_START}{now}</timestamp>")})
        });
        if !content.is_empty() && !self.hooks.is_subagent() {
            if let Some(source) = self.session_start
                && self.started.is_none()
            {
                self.in_session = true;
                self.started = Some(self.hooks.session_start(source, self.client.spec()).await);
            }
            let prompt_index = content.len() - 1;
            self.prompt_hooks(&typed, &mut content, observer).await?;
            if let Some((skill, args, forks)) = next {
                let fields = json!({
                    "expansion_type": "slash_command", "command_name": skill.name, "command_args": args,
                    "command_source": skill.source(), "prompt": typed,
                });
                let event = Event::UserPromptExpansion;
                let outcome = self
                    .hooks
                    .run(event, &[&skill.name], fields, self.client.spec())
                    .await;
                show_notices(&outcome, observer);
                if let Some(reason) = outcome.block.or(outcome.halt) {
                    bail!("a UserPromptExpansion hook blocked the prompt: {reason}");
                }
                for text in outcome.context {
                    content.push(json!({"type": "text", "text": hooks::feedback(event, &text)}));
                }
                let expanded = if skill.fork.is_some() {
                    forks
                        .run_for_user(&skill, &args, self.subagents.clone(), self.client.clone())
                        .await
                } else {
                    skill.invocation_prompt(&args).await
                }
                .map_err(anyhow::Error::msg)?;
                content[prompt_index] = json!({"type": "text", "text": expanded});
            }
        }
        let mut arrived = self.inbox.take();
        if content.is_empty() && arrived.is_empty() {
            return Ok(());
        }
        // Only for a turn that runs: what they push would start one.
        let notices = self.mode_notice().into_iter();
        arrived
            .notes
            .extend(notices.map(|text| json!({"type": "text", "text": text})));
        arrived.append(self.inbox.take());
        observer.on_delivered(&arrived.ids);
        let arrived = arrived.into_blocks();
        let arrived_len = arrived.len();
        let session_start = self.session_start;
        if let Some(prompt) = prompt.filter(|_| self.checkpoints) {
            self.history.begin(self.messages.len(), prompt);
        }
        // Tool results that arrived for a fork must come first.
        let notice = self.sync_tool_search(&[]);
        self.turn_start = Some(self.messages.len());
        self.turn_compacted = false;
        self.messages.push(Message::user(
            arrived
                .into_iter()
                .chain(notice)
                .chain(stamp)
                .chain(content)
                .collect(),
        ));
        let input = self.messages.len() - 1;
        self.prepare_input_from(input, 0).await;
        let arrived = self.messages[input].content[..arrived_len].to_vec();
        let (subagents, client, runtime) = (
            self.subagents.clone(),
            self.client.clone(),
            self.runtime.clone(),
        );
        let nested = self.hooks.is_subagent();
        let history = self.history.clone();
        let turn = crate::subagent::scope(
            subagents,
            client,
            nested,
            Box::pin(
                crate::tools::bash::COMMAND_STATS
                    .scope(Default::default(), self.run_loop(observer)),
            ),
        );
        let result = crate::session::checkpoint::scope(history, runtime.scope(turn)).await;
        if result.is_err() {
            // A compaction moves the turn's start.
            let turn_start = self.turn_start.unwrap_or_default();
            self.repair_after_error(turn_start);
            if self.checkpoints {
                self.history.truncate(self.messages.len());
            }
            // A turn that got nowhere is removed, but what had arrived for
            // the model stays: it can't be sent again.
            if self.messages.len() == turn_start && !arrived.is_empty() && !self.turn_compacted {
                self.messages.push(Message::user(arrived));
            }
            // What SessionStart hooks added went with the turn.
            if self.messages.len() <= turn_start {
                self.session_start = self.session_start.or(session_start);
            }
        }
        self.turn_start = None;
        result
    }

    /// Runs the UserPromptSubmit hooks on `typed`, the prompt as the user
    /// typed it: they may refuse it, or add to `content`.
    async fn prompt_hooks(
        &mut self,
        typed: &str,
        content: &mut Vec<Value>,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        let outcome = self
            .hooks
            .user_prompt_submit(typed, self.client.spec())
            .await;
        show_notices(&outcome, observer);
        if let Some(reason) = outcome.block.or(outcome.halt) {
            let reason = if reason.is_empty() {
                String::new()
            } else {
                format!(": {reason}")
            };
            bail!("a UserPromptSubmit hook blocked the prompt{reason}");
        }
        let added = outcome
            .context
            .iter()
            .map(|c| hooks::feedback(Event::UserPromptSubmit, c));
        content.extend(added.map(|text| json!({"type": "text", "text": text})));
        Ok(())
    }

    /// Runs the SessionStart hooks if a session starts with this request,
    /// or a subagent's SubagentStart hooks before its first one; what they
    /// add goes with it.
    async fn session_hooks(&mut self, observer: &mut dyn Observer) {
        let Some(source) = self.session_start.take() else {
            return;
        };
        // In the first user message, not the system prompt, whose cached
        // prefix other conversations in the project share.
        if self.git_status
            && matches!(source, "startup" | "clear")
            && let Some(status) = crate::prompt::git_status(&crate::tools::workdir::get()).await
            && let Some(last) = self.messages.last_mut().filter(|m| m.role == "user")
        {
            last.content
                .insert(0, json!({"type": "text", "text": status}));
        }
        let (event, outcome) = if self.hooks.is_subagent() {
            if source != "startup" {
                return;
            }
            (
                Event::SubagentStart,
                self.hooks.subagent_start(self.client.spec()).await,
            )
        } else {
            self.in_session = true;
            let outcome = match self.started.take() {
                Some(outcome) => outcome,
                None => self.hooks.session_start(source, self.client.spec()).await,
            };
            (Event::SessionStart, outcome)
        };
        show_notices(&outcome, observer);
        if let Some(reason) = &outcome.block {
            observer.on_hook(&format!("{} hook: {reason}", event.as_str()));
        }
        let added: Vec<Value> = outcome
            .context
            .iter()
            .map(|c| json!({"type": "text", "text": hooks::feedback(event, c)}))
            .collect();
        if added.is_empty() {
            return;
        }
        match self.messages.last_mut() {
            Some(last) if last.role == "user" => last.content.extend(added),
            _ => self.messages.push(Message::user(added)),
        }
    }

    /// Has a session's first request carry a snapshot of the git repository.
    pub fn set_git_status(&mut self, on: bool) {
        self.git_status = on;
    }

    /// Runs the SessionEnd hooks for `reason` if this conversation started a
    /// session, before it is cleared, replaced or dropped; returns what
    /// they have for the user.
    pub async fn end_session(&mut self, reason: &str) -> Vec<String> {
        if !std::mem::take(&mut self.in_session) {
            return Vec::new();
        }
        let outcome = self.hooks.session_end(reason, self.client.spec()).await;
        let mut notices = outcome.notices;
        notices.extend(
            outcome
                .block
                .map(|reason| format!("SessionEnd hook: {reason}")),
        );
        notices
    }

    /// Leaves the history valid after a failed turn. Tool calls that never
    /// got results are dropped; tool rounds that did run are kept, so the
    /// model knows about their side effects. A turn that got nowhere is
    /// removed entirely, so the user can simply retry.
    fn repair_after_error(&mut self, turn_start: usize) {
        let unanswered = self.messages.last().is_some_and(|m| {
            m.role == "assistant" && m.content.iter().any(|b| b["type"] == "tool_use")
        });
        if unanswered {
            self.messages.pop();
        }
        self.drop_unanswered_server_calls();
        if self.messages.len() == turn_start + 1 {
            self.messages.truncate(turn_start);
        }
        self.mark_history_rewritten();
        self.context = None;
    }

    fn keep_partial_text(&mut self, partial: String) {
        let text = json!({"type": "text", "text": partial});
        if let Some(last) = self.messages.last_mut().filter(|m| m.role == "assistant") {
            last.content.push(text);
        } else {
            self.messages.push(Message {
                role: "assistant",
                content: vec![text],
                source: Some(self.client.spec().into()),
                at: Some(crate::session::now()),
            });
        }
        self.context = None;
    }

    /// Leaves the history valid after a cancelled turn, keeping what the
    /// user asked for so the model knows the request was cut short. Tool
    /// calls that finished before it get their results; those that never
    /// did get error results saying so.
    fn repair_after_interrupt(&mut self) {
        let mut finished = std::mem::take(&mut *self.finished.lock().unwrap());
        self.mark_history_rewritten();
        self.drop_unanswered_server_calls();
        let partial = self.streaming.lock().unwrap().take();
        if let Some(partial) = partial.filter(|s| !s.is_empty()) {
            self.keep_partial_text(partial);
            self.messages.push(Message::user(vec![
                json!({"type": "text", "text": INTERRUPTED}),
            ]));
            self.context = None;
            return;
        }
        let Some(last) = self.messages.last_mut() else {
            return;
        };
        let note = json!({"type": "text", "text": INTERRUPTED});
        if last.role == "user" {
            last.content.push(note);
            return;
        }
        let mut results: Vec<Value> = last
            .content
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|t| {
                let done = t["id"].as_str().and_then(|id| finished.remove(id));
                done.unwrap_or_else(|| json!({"type": "tool_result", "tool_use_id": t["id"], "content": INTERRUPTED, "is_error": true}))
            })
            .collect();
        if !results.is_empty() {
            results.push(note);
            self.messages.push(Message::user(results));
            self.fold_repeated_results(true);
        }
    }

    /// Takes the server tool calls (`server_tool_use`) that have no result
    /// out of a last assistant message, as a paused response (`pause_turn`)
    /// can leave them: the API runs them when that message is sent last, to
    /// go on with it, and may refuse them before another message. The
    /// message goes if nothing but thinking is left of it.
    fn drop_unanswered_server_calls(&mut self) {
        let Some(last) = self.messages.last_mut().filter(|m| m.role == "assistant") else {
            return;
        };
        let answered: HashSet<String> = last
            .content
            .iter()
            .filter_map(|b| b["tool_use_id"].as_str())
            .map(str::to_string)
            .collect();
        let before = last.content.len();
        last.content.retain(|b| {
            b["type"] != "server_tool_use"
                || b["id"].as_str().is_some_and(|id| answered.contains(id))
        });
        if last.content.len() == before {
            return;
        }
        let thinking = |b: &Value| {
            matches!(
                b["type"].as_str(),
                Some("thinking" | "redacted_thinking" | "openai_reasoning")
            )
        };
        if last.content.iter().all(thinking) {
            self.messages.pop();
        }
        self.mark_history_rewritten();
        // The size counted with it no longer holds.
        self.context = None;
    }

    fn initial_tools(&self) -> (Arc<[ToolDef]>, bool) {
        // A script reaches every tool. Beside it stay those better called
        // directly, and the deferred ones. This holds for the whole turn,
        // whatever becomes of its scripts: other definitions would have the
        // conversation read again uncached.
        let mut definitions = self.tools.definitions();
        let via_code = self.tools.get("code").is_some_and(|code| {
            self.permissions
                .decide("code", Some(code.as_ref()), &json!({}), None)
                == crate::security::permissions::Decision::Allow
        });
        if via_code {
            // `/init` reads many small ranges; the lookups stay in its direct
            // tools for that turn, so it need not write a script (or shell
            // out) to read a file.
            definitions.retain(|d| {
                d.defer_loading
                    || (self.init_turn && matches!(d.name.as_str(), "read" | "grep" | "glob"))
                    || crate::tools::code::offered(&self.tools, &d.name)
            });
        }
        (definitions.into(), via_code)
    }

    /// Reserves the next request number within this turn.
    fn begin_request(&self) -> u64 {
        self.request_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn request_prefix(&self, definitions: &Arc<[ToolDef]>) -> RequestPrefix {
        let deny = crate::extensions::skills::active_rules(true);
        let tools = if deny.is_empty() {
            definitions.clone()
        } else {
            // A skill can disable code during a turn. Restore the individual
            // tools before applying the same rules to their definitions.
            let direct;
            let offered = if deny.iter().any(|r| r.matches("code", &Value::Null)) {
                direct = self.tools.definitions();
                direct.as_slice()
            } else {
                definitions.as_ref()
            };
            offered
                .iter()
                .filter(|d| !deny.iter().any(|rule| rule.matches(&d.name, &Value::Null)))
                .cloned()
                .collect()
        };
        RequestPrefix {
            system: self.system.clone(),
            tools,
            effort: crate::extensions::skills::effort().unwrap_or_else(|| self.client.effort()),
        }
    }

    /// What a request beside the conversation carries (a summary, `/btw`): the
    /// same as the last main request, to read its cache. It may offer tools
    /// the next turn won't have, but never runs a call. Without a last
    /// request on this model there is nothing cached to match: then it is
    /// what the request about to be sent has (`offered`), or a new turn's
    /// first would have.
    fn auxiliary(&mut self, offered: Option<&RequestPrefix>) -> RequestPrefix {
        if let Some(last) = &self.last_request {
            return last.prefix.clone();
        }
        offered.cloned().unwrap_or_else(|| {
            self.sync_tool_search(&[]);
            self.request_prefix(&self.initial_tools().0)
        })
    }

    fn prefix_client(&self, prefix: &RequestPrefix) -> Client {
        let mut client = self.client.for_conversation(&self.hooks.session_id());
        client.set_effort(Some(prefix.effort));
        client
    }

    async fn run_loop(&mut self, observer: &mut dyn Observer) -> Result<()> {
        // A cached read result belongs to one turn: the next user message
        // may name files that changed since.
        self.read_cache.get_mut().unwrap().clear();
        self.request_count.store(0, Ordering::Relaxed);
        let snapshot_savings = self.trim_session_snapshots();
        let (definitions, via_code) = self.initial_tools();
        // Whether a Stop hook already kept this turn going.
        let mut stop_hook_active = false;
        // Whether the last response paused, to be sent back as it is.
        let mut paused = false;
        let mut requests = 0u64;
        let mut compaction = compact::TurnState::default();
        let mut unanswered = steer::Unanswered::default();

        loop {
            if self.max_turns.is_some_and(|n| requests >= u64::from(n)) {
                bail!("agent reached its configured maxTurns limit ({requests})");
            }
            requests += 1;
            let round_start = Instant::now();
            let mut save_input_ms = 0;
            observer.on_metrics(
                json!({"type":"round_start","round":requests,"at":crate::protocol::unix_now()}),
            );
            // What arrived meanwhile goes after the prompt or the tool
            // results; a paused response goes on first.
            let arrived = if std::mem::take(&mut paused) {
                inbox::Arrived::default()
            } else {
                self.inbox.take()
            };
            let received_input = !arrived.is_empty();
            if received_input {
                // The user may have changed files while replying.
                self.read_cache.get_mut().unwrap().clear();
                observer.on_delivered(&arrived.ids);
                let expects_reply = !self.hooks.is_subagent();
                let boundary = steer::deliver(
                    &mut self.messages,
                    arrived,
                    expects_reply.then_some(&mut unanswered),
                );
                self.prepare_input_from(boundary.0, boundary.1).await;
            }
            // A first request can take minutes or be killed before the first
            // tool result. Save the input (and any newly drained inbox entries)
            // before crossing that boundary in the desktop SQLite store.
            if (requests == 1 || received_input)
                && self
                    .autosave
                    .as_ref()
                    .is_some_and(|s| s.supports_incremental())
            {
                let start = Instant::now();
                self.save_round(observer);
                save_input_ms = start.elapsed().as_millis();
            }
            // Its report is all a limited agent leaves behind.
            if requests > 1
                && self.max_turns.is_some_and(|n| requests == u64::from(n))
                && let Some(last) = self.messages.last_mut().filter(|m| m.role == "user")
            {
                last.content.push(json!({"type": "text", "text":
                    "<harness-progress>This is your last step: calls you make now are not answered. Write your \
                     report from what you have, and say what is left open.</harness-progress>"}));
            }
            let prefix = self.request_prefix(&definitions);
            let mut phases = json!({"type":"round_model","round":requests,"save_input_ms":save_input_ms,
                "prepare_ms":round_start.elapsed().as_millis(),"via_code":via_code});
            if requests == 1 && snapshot_savings > 0 {
                phases["snapshot_bytes_saved"] = json!(snapshot_savings);
            }
            let response = self
                .request(prefix, observer, &mut phases, &mut compaction, requests)
                .await;
            phases["round_elapsed_ms"] = json!(round_start.elapsed().as_millis());
            phases["ok"] = json!(response.is_ok());
            observer.on_metrics(phases);
            // A message is waiting that the next request takes along.
            let Some(response) = response? else { continue };
            let stop_reason = response.stop_reason.as_deref().unwrap_or("");

            if stop_reason == "refusal" {
                let detail = response
                    .stop_details
                    .map(|d| d.to_string())
                    .unwrap_or_default();
                bail!("the model declined this request {detail}");
            }

            let context = response.context();
            let content = response.content;
            unanswered.check(&content);
            let tool_uses: Vec<Value> = content
                .iter()
                .filter(|b| b["type"] == "tool_use")
                .cloned()
                .collect();
            // Never persist a truncated call without a result, or report a
            // reasoning-only response as a completed answer.
            if stop_reason == "max_tokens" {
                if !tool_uses.is_empty() {
                    bail!(
                        "response hit max_tokens while writing a tool call; raise HARNESS_MAX_TOKENS"
                    );
                }
                if !content.iter().any(|block| {
                    block["type"] == "text"
                        && block["text"]
                            .as_str()
                            .is_some_and(|text| !text.trim().is_empty())
                }) {
                    bail!(
                        "max_tokens reached before any answer was generated; lower effort or raise HARNESS_MAX_TOKENS"
                    );
                }
            }
            self.messages.push(Message {
                role: "assistant",
                content,
                source: Some(self.client.spec().to_string()),
                at: Some(crate::session::now()),
            });
            if let Some(tokens) = context {
                self.context = Some((self.messages.len(), tokens));
            }
            observer.on_context(self.context_tokens(), self.context_window());

            match stop_reason {
                "tool_use" => {}
                // Some gateways leave the reason out, or say `end_turn`, after
                // tool calls: the calls stand, and must have results.
                "" | "end_turn" if !tool_uses.is_empty() => {}
                // A server tool paused the response: it goes on from here.
                "pause_turn" => {
                    paused = true;
                    continue;
                }
                "max_tokens" => {
                    observer.on_text_delta("[stopped: max_tokens reached]");
                    observer.on_text_end();
                    return Ok(());
                }
                // Another reason may have cut a call short, as max_tokens can.
                _ if !tool_uses.is_empty() => bail!(
                    "the response stopped ({stop_reason}) while it made tool calls; they were not run"
                ),
                // Something arrived while the model was answering: it
                // carries on with that rather than end the turn.
                _ if self.inbox.wants_turn() => continue,
                // A Stop hook may send the model back to work.
                _ if self.stop_hooks(&mut stop_hook_active, observer).await => continue,
                _ => return Ok(()),
            }

            self.checkpoint_calls(&tool_uses)?;
            let tools_start = Instant::now();
            let (mut results, halted, activity) = self
                .run_cached_calls(&tool_uses, &response.invalid_tool_inputs, observer)
                .await;
            let tools_ms = tools_start.elapsed().as_millis();
            let commands = crate::tools::bash::take_round_stats();
            if let Some(reminder) = unanswered.reminder() {
                results.push(json!({
                    "type": "text",
                    "text": format!("<harness-progress>{reminder}</harness-progress>")
                }));
            }
            self.messages.push(Message::user(results));
            let fold = Instant::now();
            self.fold_repeated_results(true);
            let fold_ms = fold.elapsed().as_millis();
            self.finished.lock().unwrap().clear();
            let save = Instant::now();
            self.save_round(observer);
            observer.on_metrics(json!({"type":"round_tools","round":requests,"tools_ms":tools_ms,
                "commands":commands,"lookups":activity.lookups,
                "top_level_read_cache":{"hits":activity.read_cache_hits,"misses":activity.read_cache_misses,
                    "batch_reuses":activity.batch_reuses,"cleared":activity.changed || activity.other},
                "fold_ms":fold_ms,"save_round_ms":save.elapsed().as_millis(),
                "round_elapsed_ms":round_start.elapsed().as_millis(),"tool_count":tool_uses.len()}));
            if halted {
                return Ok(());
            }
        }
    }

    /// Sends the conversation, streaming what comes back to `observer`, and
    /// counts the tokens it took. `None` if it was given up for a message
    /// that waits in the inbox.
    async fn request(
        &mut self,
        prefix: RequestPrefix,
        observer: &mut dyn Observer,
        phases: &mut Value,
        compaction: &mut compact::TurnState,
        round: u64,
    ) -> Result<Option<Response>> {
        let estimate = Instant::now();
        let size = self.context_size(&prefix.tools);
        let due = self.compaction_due(size);
        phases["estimated_input_tokens"] = json!(size);
        phases["estimate_ms"] = json!(estimate.elapsed().as_millis());
        // What to say if the request does not fit after all.
        let mut failed = None;
        let mut kept = false;
        if let Some(due) = due {
            match self
                .relieve(due, &prefix, compaction, observer, phases)
                .await?
            {
                Relief::Compacted => {}
                Relief::Kept => kept = true,
                Relief::Failed(error) => {
                    observer.on_metrics(json!({"type":"compact_skipped","round":round}));
                    observer.on_hook(&format!(
                        "Automatic compaction failed; going on with the full history: {error:#}"
                    ));
                    failed = Some(error);
                }
            }
        }
        let hooks = Instant::now();
        self.session_hooks(observer).await;
        let mut hooks_ms = hooks.elapsed().as_millis();
        phases["session_hooks_ms"] = json!(hooks_ms);
        let mut response = self.request_once(&prefix, observer).await;
        // A gateway may have a smaller limit or a different tokenizer.
        // Retry a rejected request once, without running tools twice or
        // bypassing a PreCompact veto. A lone pending prompt cannot shrink.
        if response.as_ref().is_err_and(compact::is_context_overflow) {
            if let Some(error) = failed {
                return Err(error);
            }
            if due != Some(Due::Window) && !kept && self.messages.len() > 1 {
                match self
                    .relieve(Due::Overflow, &prefix, compaction, observer, phases)
                    .await?
                {
                    Relief::Compacted => {
                        let hooks = Instant::now();
                        self.session_hooks(observer).await;
                        hooks_ms += hooks.elapsed().as_millis();
                        phases["session_hooks_ms"] = json!(hooks_ms);
                        response = self.request_once(&prefix, observer).await;
                    }
                    Relief::Kept => {}
                    Relief::Failed(error) => return Err(error),
                }
            }
        }
        let response = match response {
            Ok(Some(response)) => response,
            Ok(None) => return Ok(None),
            Err(error) => {
                let details = crate::llm::retry_reason(&error);
                let kind = match details.to_ascii_lowercase() {
                    s if s.contains("429") || s.contains("rate limit") => "rate_limit",
                    s if s.contains("401") || s.contains("authentication") => {
                        "authentication_failed"
                    }
                    s if s.contains("403") => "permission_error",
                    s if s.contains("overloaded") || s.contains("529") => "server_overloaded",
                    _ => "unknown",
                };
                let fields = json!({"error":kind, "error_details":details, "last_assistant_message":self.last_text(0)});
                let outcome = self
                    .hooks
                    .run(Event::StopFailure, &[kind], fields, self.client.spec())
                    .await;
                show_notices(&outcome, observer);
                return Err(error);
            }
        };
        if let Some(usage) = &response.usage {
            self.usage.record(self.client.spec(), usage);
            observer.on_usage(usage);
        }
        Ok(Some(response))
    }

    /// A steer can close an unfinished stream. Keep visible text but
    /// never admit a tool based on an incomplete model response.
    async fn request_once(
        &mut self,
        prefix: &RequestPrefix,
        observer: &mut dyn Observer,
    ) -> Result<Option<Response>> {
        let (log, model) = (&self.usage, self.client.spec());
        let request = self.begin_request();
        let started = Instant::now();
        let at = crate::protocol::unix_now();
        let mut trace = crate::llm::trace::Trace::new(started);
        let mut first_bytes: Option<Instant> = None;
        let mut partial_usage: Option<Usage> = None;
        let mut text_open = false;
        let mut on_event = |event: StreamEvent| match event {
            StreamEvent::RequestStart => {
                text_open = false;
                let at = crate::protocol::unix_now();
                first_bytes = None;
                self.runtime.manager().request_started();
                observer.on_request_start_at(at);
            }
            StreamEvent::ResponseBytes(bytes) => {
                if bytes > 0 && first_bytes.is_none() {
                    first_bytes = Some(Instant::now());
                    observer.on_response_start();
                }
                observer.on_response_bytes(bytes);
            }
            StreamEvent::TextDelta(text) => {
                if !text_open && !text.is_empty() {
                    self.runtime.manager().responded();
                }
                text_open = true;
                if let Some(partial) = self.streaming.lock().unwrap().as_mut() {
                    partial.push_str(text);
                }
                observer.on_text_delta(text);
            }
            StreamEvent::TextEnd => {
                text_open = false;
                observer.on_text_end();
            }
            StreamEvent::ThinkingDelta(text) => observer.on_thinking_delta(text),
            StreamEvent::ToolInputStart(name) => {
                observer.on_tool_input_start(name);
            }
            StreamEvent::ToolInputDelta(json) => observer.on_tool_input_delta(json),
            StreamEvent::PartialUsage(usage) => {
                partial_usage = Some(usage);
                log.record(model, &usage);
                observer.on_usage(&usage);
            }
            StreamEvent::Retry {
                error,
                attempt,
                max,
                wait,
            } => {
                observer.on_retry_start(attempt, max);
                observer.on_retry_at(error, attempt, max, wait, crate::protocol::unix_now());
            }
        };
        let client = self.prefix_client(prefix);
        let attempt = Attempt {
            hooks: &self.hooks,
            model,
            streaming: &self.streaming,
            notices: Mutex::default(),
        };
        let response = Box::pin(client.create_observed(
            &prefix.system,
            &prefix.tools,
            &self.messages,
            &mut on_event,
            Some(&attempt),
            &mut trace,
        ));
        // Prefer a completed response at the boundary. A partial tool input
        // is never part of history, so it does not need an invented result.
        let response = tokio::select! {
            biased;
            response = response => Some(response),
            _ = crate::runtime::steer_after(&self.inbox, Duration::from_secs(1)) => None,
        }
        .transpose();
        if matches!(response, Ok(Some(_))) {
            self.runtime.manager().responded();
        }
        for text in attempt.notices.into_inner().unwrap() {
            observer.on_hook(&text);
        }
        trace.note_media_origins(&self.messages);
        {
            let mut metrics = trace.metrics(
                "main",
                self.messages.len(),
                prefix.system.len(),
                prefix.tools.len(),
                self.last_request.as_ref().and_then(|last| last.head),
            );
            if self.messages.first().is_some_and(is_compacted)
                && !self.messages.iter().any(|m| m.role == "assistant")
            {
                metrics["after_compaction"] = json!(true);
            }
            self.usage.record_transfer(
                model,
                metrics["user_image_count"].as_u64().unwrap_or(0),
                metrics["tool_image_count"].as_u64().unwrap_or(0),
                metrics["media_bytes"].as_u64().unwrap_or(0),
                metrics["total_wire_bytes"].as_u64().unwrap_or(0),
            );
            let timing = RequestTiming {
                request,
                model: model.to_string(),
                at,
                metrics,
                duration_ms: started.elapsed().as_millis() as u64,
                ttft_ms: first_bytes
                    .map(|first| first.saturating_duration_since(started).as_millis() as u64),
                usage: response
                    .as_ref()
                    .ok()
                    .and_then(|r| r.as_ref()?.usage)
                    .or(partial_usage),
                error: match &response {
                    Ok(Some(_)) => None,
                    Ok(None) => Some("given up for a message from the user".into()),
                    Err(e) => Some(crate::llm::retry_reason(e)),
                },
            };
            observer.on_request_end(&timing);
        }
        if matches!(response, Ok(None)) {
            if text_open {
                observer.on_text_end();
            }
            let partial = self.streaming.lock().unwrap().take();
            if let Some(text) = partial.filter(|text| !text.trim().is_empty()) {
                self.keep_partial_text(text);
            }
        }
        if let Ok(Some(_)) = &response {
            self.last_request = Some(LastRequest {
                prefix: prefix.clone(),
                head: trace.head,
            });
        }
        response
    }

    /// Runs the Stop hooks as the model ends its turn; true if one sends it
    /// back to work, with its reason added to the history. `active` says
    /// whether one did already in this turn.
    async fn stop_hooks(&mut self, active: &mut bool, observer: &mut dyn Observer) -> bool {
        let last = self.last_text(self.conversation_len() - 1);
        let outcome = self.hooks.stop(*active, &last, self.client.spec()).await;
        show_notices(&outcome, observer);
        let event = self.hooks.stop_event();
        let (None, Some(reason)) = (outcome.halt, outcome.block) else {
            return false;
        };
        observer.on_hook(&format!("{} hook: {reason}", event.as_str()));
        let feedback = json!({"type": "text", "text": hooks::feedback(event, &reason)});
        self.messages.push(Message::user(vec![feedback]));
        *active = true;
        true
    }
}

/// Whether `block` is the time [`Agent`] noted for a user's message.
pub fn is_timestamp(block: &Value) -> bool {
    block["type"] == "text"
        && block["text"]
            .as_str()
            .is_some_and(|t| t.starts_with(TIMESTAMP_START))
}

/// Whether `block` is what [`Agent`] adds to a user's message on its own:
/// the time, the git snapshot a session starts with, or the announcement of
/// a message sent while it worked.
pub fn is_added(block: &Value) -> bool {
    is_timestamp(block)
        || (block["type"] == "text"
            && block["text"]
                .as_str()
                .is_some_and(|t| t.starts_with(GIT_STATUS_START) || t.starts_with(steer::START)))
}

/// The prompt in a user message's `content`: its last text block.
fn prompt_text(content: &[Value]) -> String {
    let text = content
        .iter()
        .rev()
        .find(|b| b["type"] == "text")
        .and_then(|b| b["text"].as_str());
    text.unwrap_or_default().to_string()
}

/// Passes what hooks had for the user on to the frontend.
fn show_notices(outcome: &Outcome, observer: &mut dyn Observer) {
    for notice in &outcome.notices {
        observer.on_hook(notice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Providers;
    use crate::settings::Settings;
    use crate::tools::{FileTracker, GlobTool, GrepTool, ReadTool, Tool, ToolRegistry, WriteTool};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Records the calls and results an observer sees.
    #[derive(Default)]
    struct Recorder {
        calls: Vec<(String, String)>,
        results: Vec<(String, String)>,
    }

    impl Observer for Recorder {
        fn on_text_delta(&mut self, _: &str) {}
        fn on_text_end(&mut self) {}
        fn on_tool_call(&mut self, name: &str, _: &Value) {
            self.calls.push((String::new(), name.to_string()));
        }
        fn on_tool_call_id(&mut self, id: &str, name: &str, _: &Value) {
            self.calls.push((id.to_string(), name.to_string()));
        }
        fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
            self.results
                .push((name.to_string(), output.content.clone()));
        }
        fn on_tool_result_id(&mut self, _: &str, name: &str, output: &ToolOutput) {
            self.results
                .push((name.to_string(), output.content.clone()));
        }
    }

    /// A read tool that counts how often it actually runs: the first call is
    /// the real read, later ones would be repeats the cache should answer.
    struct CountingRead {
        inner: ReadTool,
        runs: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Tool for CountingRead {
        fn name(&self) -> &str {
            "grep"
        }
        fn description(&self) -> &str {
            "counting stand-in for a read-only tool"
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]})
        }
        fn read_only(&self) -> bool {
            true
        }
        async fn run(&self, input: Value) -> ToolOutput {
            self.runs.fetch_add(1, Ordering::Relaxed);
            self.inner.run(input).await
        }
    }

    /// An observer that records the timing callbacks alongside tool events.
    #[derive(Default)]
    struct TimingRecorder {
        calls: Vec<(String, String, u64)>,
        results: Vec<(String, String, u64, u64)>,
        requests: Vec<(u64, String, u64, Option<u64>, Option<Usage>, Option<String>)>,
        starts: Vec<u64>,
        retries: Vec<(u32, u32, u64)>,
    }

    impl Observer for TimingRecorder {
        fn on_text_delta(&mut self, _: &str) {}
        fn on_text_end(&mut self) {}
        fn on_tool_call(&mut self, name: &str, input: &Value) {
            self.on_tool_call_id("", name, input);
        }
        fn on_tool_call_id(&mut self, id: &str, name: &str, input: &Value) {
            self.on_tool_call_timed(id, name, input, 0);
        }
        fn on_tool_call_timed(&mut self, id: &str, name: &str, _: &Value, at: u64) {
            self.calls.push((id.to_string(), name.to_string(), at));
        }
        fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
            self.on_tool_result_id("", name, output);
        }
        fn on_tool_result_id(&mut self, id: &str, name: &str, output: &ToolOutput) {
            self.on_tool_result_timed(id, name, output, 0, Duration::ZERO);
        }
        fn on_tool_result_timed(
            &mut self,
            id: &str,
            name: &str,
            output: &ToolOutput,
            at: u64,
            duration: Duration,
        ) {
            self.results.push((
                id.to_string(),
                name.to_string(),
                at,
                duration.as_millis() as u64,
            ));
            let _ = output;
        }
        fn on_request_start_at(&mut self, at: u64) {
            self.starts.push(at);
        }
        fn on_request_end(&mut self, timing: &RequestTiming) {
            self.requests.push((
                timing.request,
                timing.model.clone(),
                timing.duration_ms,
                timing.ttft_ms,
                timing.usage,
                timing.error.clone(),
            ));
        }
        fn on_retry_at(
            &mut self,
            _error: &anyhow::Error,
            attempt: u32,
            max: u32,
            _wait: Duration,
            at: u64,
        ) {
            self.retries.push((attempt, max, at));
        }
        fn on_usage(&mut self, _usage: &Usage) {}
    }

    fn make_agent(tools: ToolRegistry) -> Agent {
        let settings = Settings::parse(
            r#"{"providers":{"test":{"protocol":"anthropic","base_url":"http://127.0.0.1:9","api_key":"test-key"}},"model":"test/model"}"#,
        )
        .unwrap();
        let providers = Providers::from_parts(&settings, &|_: &str| None).unwrap();
        let client = crate::llm::Client::new(providers).unwrap();
        Agent::new(client, tools, "system")
    }

    fn tool_use(id: &str, name: &str, input: Value) -> Value {
        json!({"type": "tool_use", "id": id, "name": name, "input": input})
    }

    #[tokio::test]
    async fn cancelled_and_steered_images_only_prepare_new_blocks() {
        use base64::Engine as _;
        let mut pixels = image::RgbImage::new(512, 512);
        for (index, pixel) in pixels.pixels_mut().enumerate() {
            let v = (index as u32).wrapping_mul(2654435761);
            *pixel = image::Rgb([(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8]);
        }
        let mut png = std::io::Cursor::new(Vec::new());
        pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        assert!(data.len() > 384 * 1024);
        let image =
            json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":data}});
        // A wake drains the inbox before the first request. Cancel at the
        // first encoder yield, while the queued image has a saved receipt.
        let mut wake = make_agent(ToolRegistry::new());
        wake.inbox.push_message(vec![image.clone()], Some(10));
        {
            let mut observer = Recorder::default();
            let run = wake.run_turn(Vec::new(), &mut observer);
            tokio::pin!(run);
            assert!(futures::poll!(&mut run).is_pending());
        }
        assert!(wake.preparing_input.is_some());
        assert!(wake.messages[0].content.contains(&image));
        wake.finish_cancelled().await;
        assert_eq!(wake.inbox.take_receipts(), vec![10]);
        assert_eq!(
            wake.messages[0]
                .content
                .iter()
                .filter(|b| b["source"]["media_type"] == "image/jpeg")
                .count(),
            1
        );

        let mut agent = make_agent(ToolRegistry::new());
        agent.messages.push(Message::user(vec![
            json!({"type":"tool_result","tool_use_id":"a","content":"done"}),
            image.clone(),
        ]));
        agent.inbox.push_message(vec![image.clone()], Some(11));
        let (start, offset) = steer::deliver(&mut agent.messages, agent.inbox.take(), None);
        assert_eq!((start, offset), (0, 2));
        {
            let task = agent.prepare_input_from(start, offset);
            tokio::pin!(task);
            assert!(futures::poll!(&mut task).is_pending());
        }
        agent.finish_cancelled().await;
        let content = &agent.messages[0].content;
        assert_eq!(content[1], image);
        assert_eq!(
            content.last().unwrap()["source"]["media_type"],
            "image/jpeg"
        );
        let id = agent.inbox.push_message(vec![image], Some(12));
        assert_eq!(agent.preserve_pending_input(), vec![id]);
        assert_eq!(
            agent.messages[1].content[0]["source"]["media_type"],
            "image/jpeg"
        );
        assert_eq!(agent.inbox.take_receipts(), vec![11, 12]);
    }

    #[tokio::test]
    async fn repeated_read_only_call_is_short_circuited_from_cache() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "alpha\nbeta\n").unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolRegistry::new();
        tools.register(CountingRead {
            inner: ReadTool::new(FileTracker::default()),
            runs: runs.clone(),
        });
        let agent = make_agent(tools);
        let mut observer = Recorder::default();
        let read = |id: &str| tool_use(id, "grep", json!({"path": file.to_string_lossy()}));
        // First round runs the tool and caches its result.
        let (results, halted, _) = agent
            .run_cached_calls(&[read("call_1")], &HashMap::new(), &mut observer)
            .await;
        assert!(!halted);
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert!(
            !results[0]["content"]
                .as_str()
                .unwrap()
                .contains("Same as result")
        );
        // Second round repeats it: the cached text plus the note, no rerun.
        let (results, _, _) = agent
            .run_cached_calls(&[read("call_2")], &HashMap::new(), &mut observer)
            .await;
        assert_eq!(
            runs.load(Ordering::Relaxed),
            1,
            "the repeated call must not run"
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["tool_use_id"], json!("call_2"));
        let text = results[0]["content"].as_str().unwrap();
        assert!(text.contains("alpha"), "{text}");
        assert!(
            text.contains("Same as result call_1 above, not re-executed."),
            "{text}"
        );
        // The observer saw the cached call and its reused output too.
        assert_eq!(observer.calls.len(), 2);
        assert_eq!(observer.results.len(), 2);
        assert!(
            observer.results[1].1.contains("Same as result call_1"),
            "{}",
            observer.results[1].1
        );
        // A different input is not the cached call: it runs.
        std::fs::write(&file, "gamma\n").unwrap();
        let (results, _, _) = agent
            .run_cached_calls(
                &[tool_use(
                    "call_3",
                    "grep",
                    json!({"path": file.to_string_lossy(), "limit": 1}),
                )],
                &HashMap::new(),
                &mut observer,
            )
            .await;
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        assert!(results[0]["content"].as_str().unwrap().contains("gamma"));
    }

    #[tokio::test]
    async fn identical_calls_in_one_batch_share_one_run() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "shared\n").unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolRegistry::new();
        tools.register(CountingRead {
            inner: ReadTool::new(FileTracker::default()),
            runs: runs.clone(),
        });
        let agent = make_agent(tools);
        let mut observer = Recorder::default();
        let call = |id: &str| tool_use(id, "grep", json!({"path": file.to_string_lossy()}));
        let (results, _, _) = agent
            .run_cached_calls(
                &[call("call_1"), call("call_2")],
                &HashMap::new(),
                &mut observer,
            )
            .await;
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert!(
            !results[0]["content"]
                .as_str()
                .unwrap()
                .contains("Same as result")
        );
        let second = results[1]["content"].as_str().unwrap();
        assert!(second.contains("shared"), "{second}");
        assert!(
            second.contains("Same as result call_1 above, not re-executed."),
            "{second}"
        );
        // Parameter order does not matter for the key.
        let reordered = tool_use("call_3", "grep", json!({"path": file.to_string_lossy()}));
        let (results, _, _) = agent
            .run_cached_calls(&[reordered], &HashMap::new(), &mut observer)
            .await;
        assert!(
            results[0]["content"]
                .as_str()
                .unwrap()
                .contains("Same as result call_1")
        );
        assert_eq!(runs.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_write_invalidates_cached_reads_and_side_effect_tools_are_never_cached() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "before\n").unwrap();
        let files = FileTracker::default();
        files.record(&file);
        let runs = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolRegistry::new();
        tools.register(CountingRead {
            inner: ReadTool::new(files.clone()),
            runs: runs.clone(),
        });
        tools.register(WriteTool::new(files));
        let agent = make_agent(tools);
        let mut observer = Recorder::default();
        let read = |id: &str| tool_use(id, "grep", json!({"path": file.to_string_lossy()}));
        let _ = agent
            .run_cached_calls(&[read("call_1")], &HashMap::new(), &mut observer)
            .await;
        // A write in the same round clears the cache even if a read in that
        // round was recorded: run the write after a fresh cached read.
        let write = tool_use(
            "write_1",
            "write",
            json!({"path": file.to_string_lossy(), "content": "after\n"}),
        );
        let _ = agent
            .run_cached_calls(&[write], &HashMap::new(), &mut observer)
            .await;
        let (results, _, _) = agent
            .run_cached_calls(&[read("call_2")], &HashMap::new(), &mut observer)
            .await;
        assert_eq!(
            runs.load(Ordering::Relaxed),
            2,
            "the write invalidated the cached read"
        );
        let text = results[0]["content"].as_str().unwrap();
        assert!(text.contains("after"), "{text}");
        assert!(!text.contains("Same as result"), "{text}");

        // A tool with side effects is never cached, even with identical input.
        let mut tools = ToolRegistry::new();
        let fresh = dir.path().join("fresh.txt");
        tools.register(WriteTool::new(FileTracker::default()));
        let agent = make_agent(tools);
        let mut observer = Recorder::default();
        let write = |id: &str| {
            tool_use(
                id,
                "write",
                json!({"path": fresh.to_string_lossy(), "content": "same\n"}),
            )
        };
        let (first, _, _) = agent
            .run_cached_calls(&[write("w1")], &HashMap::new(), &mut observer)
            .await;
        assert!(
            !first[0]["is_error"].as_bool().unwrap_or(false),
            "{}",
            first[0]["content"]
        );
        let (second, _, _) = agent
            .run_cached_calls(&[write("w2")], &HashMap::new(), &mut observer)
            .await;
        assert!(
            !second[0]["content"]
                .as_str()
                .unwrap()
                .contains("Same as result"),
            "write must run again, not be cached"
        );
        assert!(agent.read_cache.lock().unwrap().is_empty());
    }

    #[test]
    fn glob_and_grep_are_cacheable_and_other_tools_are_not() {
        let mut tools = ToolRegistry::new();
        tools.register(GlobTool);
        tools.register(GrepTool);
        tools.register(ReadTool::new(FileTracker::default()));
        let hooks = super::Hooks::with_config(Arc::new(std::collections::BTreeMap::new()));
        for name in ["read", "glob", "grep"] {
            assert!(cacheable_read_call(&tools, &hooks, name), "{name}");
        }
        for name in ["write", "edit", "bash", "code", "bash_output", "wait_tasks"] {
            assert!(!cacheable_read_call(&tools, &hooks, name), "{name}");
        }
        let configured: crate::extensions::hooks::Config = serde_json::from_value(json!({
            "PostToolUse": [{"matcher": "Read", "hooks": [{"type": "command", "command": "true"}]}]
        }))
        .unwrap();
        let hooked = super::Hooks::with_config(Arc::new(configured));
        assert!(!cacheable_read_call(&tools, &hooked, "read"));
    }

    #[tokio::test]
    async fn same_file_edits_keep_model_order_despite_different_hook_latencies() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("target.txt");
        std::fs::write(&file, "one").unwrap();
        let mut tools = ToolRegistry::new();
        let files = FileTracker::default();
        tools.register(ReadTool::new(files.clone()));
        tools.register(crate::tools::EditTool::new(files));
        let mut agent = make_agent(tools);
        let config = serde_json::from_value(json!({
            "PreToolUse": [{"matcher": "Edit", "hooks": [{"type": "command", "command": "if grep -q 'first-op'; then sleep 0.25; fi"}]}]
        })).unwrap();
        agent.set_hooks(super::Hooks::with_config(Arc::new(config)));
        let calls = [
            tool_use(
                "first-op",
                "edit",
                json!({"file_path": "target.txt", "old_string": "one", "new_string": "two"}),
            ),
            tool_use(
                "second-op",
                "edit",
                json!({"path": file, "old_string": "two", "new_string": "three"}),
            ),
        ];
        let mut observer = Recorder::default();
        let invalid = HashMap::new();
        let batch = agent.run_calls(&calls, &invalid, &mut observer);
        let (results, _, _) = crate::tools::workdir::scope(
            Some(dir.path().to_owned()),
            agent.runtime.clone().scope(batch),
        )
        .await;
        assert!(
            results.iter().all(|result| result["is_error"] == false),
            "{results:?}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "three");
        assert_eq!(agent.runtime.snapshot()["calls"], json!([]));
    }

    #[tokio::test]
    async fn slow_pre_hook_yields_without_holding_or_reordering_peer_results() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("peer.txt");
        std::fs::write(&file, "peer").unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(crate::tools::BashTool);
        tools.register(ReadTool::new(FileTracker::default()));
        let mut agent = make_agent(tools);
        let config = serde_json::from_value(json!({
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "touch hook; sleep 15"}]}]
        })).unwrap();
        agent.set_hooks(super::Hooks::with_config(Arc::new(config)));
        let calls = [
            tool_use("a", "bash", json!({"command": "touch forbidden"})),
            tool_use("b", "read", json!({"path": file})),
        ];
        let mut observer = Recorder::default();
        let run = async {
            let invalid = HashMap::new();
            let batch = agent.run_calls(&calls, &invalid, &mut observer);
            let steer = async {
                while !dir.path().join("hook").exists()
                    || !agent.finished.lock().unwrap().contains_key("b")
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                agent
                    .inbox
                    .push_message(vec![json!({"type": "text", "text": "change"})], None);
            };
            let ((results, _, _), ()) = tokio::join!(batch, steer);
            assert_eq!(results[0]["tool_use_id"], "a");
            assert_eq!(results[0]["is_error"], true);
            assert!(results[0]["content"].as_str().unwrap().contains("Not run"));
            assert_eq!(results[1]["tool_use_id"], "b");
            assert_eq!(results[1]["is_error"], false);
            assert!(!dir.path().join("forbidden").exists());
        };
        let scoped = crate::tools::workdir::scope(
            Some(dir.path().to_owned()),
            agent.runtime.clone().scope(run),
        );
        tokio::time::timeout(Duration::from_secs(5), scoped)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_tool_hook_disables_reuse_so_the_hook_sees_every_call() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "hooked\n").unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolRegistry::new();
        tools.register(CountingRead {
            inner: ReadTool::new(FileTracker::default()),
            runs: runs.clone(),
        });
        let config: crate::extensions::hooks::Config = serde_json::from_value(json!({
            "PostToolUse": [{"matcher": "grep", "hooks": [{"type": "command", "command": "true"}]}]
        }))
        .unwrap();
        let mut agent = make_agent(tools);
        agent.set_hooks(super::Hooks::with_config(Arc::new(config)));
        let mut observer = Recorder::default();
        let call = |id: &str| tool_use(id, "grep", json!({"path": file.to_string_lossy()}));
        let _ = agent
            .run_cached_calls(&[call("call_1")], &HashMap::new(), &mut observer)
            .await;
        let (second, _, _) = agent
            .run_cached_calls(&[call("call_2")], &HashMap::new(), &mut observer)
            .await;
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        assert!(
            !second[0]["content"]
                .as_str()
                .unwrap()
                .contains("Same as result")
        );
    }

    /// Records when each timing callback fired, to check ordering and values.
    #[tokio::test]
    async fn tool_timing_reports_start_and_duration_for_fresh_and_cached_calls() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "alpha\n").unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(ReadTool::new(FileTracker::default()));
        let agent = make_agent(tools);
        let mut observer = TimingRecorder::default();
        let call = |id: &str| tool_use(id, "read", json!({"path": file.to_string_lossy()}));
        let before = crate::protocol::unix_now();
        let _ = agent
            .run_cached_calls(&[call("c1")], &HashMap::new(), &mut observer)
            .await;
        // A repeated read is answered from the cache and still reports timing.
        let _ = agent
            .run_cached_calls(&[call("c2")], &HashMap::new(), &mut observer)
            .await;
        let after = crate::protocol::unix_now();
        assert_eq!(observer.calls.len(), 2);
        assert_eq!(observer.results.len(), 2);
        assert_eq!(observer.calls[0].0, "c1");
        assert_eq!(observer.calls[1].0, "c2");
        for (id, _, at) in &observer.calls {
            assert!(*at >= before && *at <= after, "{id}: {at}");
        }
        for (id, _, at, duration) in &observer.results {
            assert!(*at >= before && *at <= after, "{id}: {at}");
            // Non-negative elapsed time (u64 cannot be negative).
            assert!(*duration < 60_000, "{id}: {duration}");
        }
        let fresh = &observer.results[0];
        assert_eq!(fresh.1, "read");
        assert_eq!(observer.results[1].0, "c2");
        assert_eq!(observer.results[1].3, 0);
    }

    #[test]
    fn request_and_tool_events_carry_optional_timing_fields() {
        let usage = Usage {
            input_tokens: 10,
            cache_read_tokens: 2,
            cache_write_tokens: 3,
            output_tokens: 4,
        };
        let request = crate::protocol::Request::new(
            2,
            "test/model",
            1_700_000_000,
            42,
            Some(7),
            Some(&usage),
            None,
        );
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["type"], "request");
        assert_eq!(value["request"], 2);
        assert_eq!(value["model"], "test/model");
        assert_eq!(value["at"], 1_700_000_000);
        assert_eq!(value["duration_ms"], 42);
        assert_eq!(value["ttft_ms"], 7);
        assert_eq!(value["usage"]["input_tokens"], 10);
        assert_eq!(value["usage"]["cache_read_tokens"], 2);
        assert_eq!(value["usage"]["cache_write_tokens"], 3);
        assert_eq!(value["usage"]["output_tokens"], 4);
        assert_eq!(value["ok"], true);
        assert!(value.get("error").is_none());
        // A failed request carries the error and ok:false; absent ttft/usage
        // are omitted rather than null.
        let failed = crate::protocol::Request::new(
            3,
            "test/model",
            1_700_000_001,
            500,
            None,
            None,
            Some("stream ended before message_stop"),
        );
        let value = serde_json::to_value(failed).unwrap();
        assert_eq!(value["ok"], false);
        assert!(value.get("ttft_ms").is_none());
        assert!(value.get("usage").is_none());
        assert_eq!(value["error"], "stream ended before message_stop");
        // Constructors stay compatible without the optional fields.
        let call = serde_json::to_value(crate::protocol::ToolCall::new(
            Some("c1"),
            "read",
            &json!({}),
        ))
        .unwrap();
        assert!(call.get("at").is_none(), "{call}");
        let call = serde_json::to_value(
            crate::protocol::ToolCall::new(Some("c1"), "read", &json!({})).with_at(1_700_000_000),
        )
        .unwrap();
        assert_eq!(call["at"], 1_700_000_000);
        let result = serde_json::to_value(crate::protocol::ToolResult::new(
            Some("c1"),
            "read",
            "ok",
            None,
            false,
        ))
        .unwrap();
        assert!(
            result.get("at").is_none() && result.get("duration_ms").is_none(),
            "{result}"
        );
        let result = serde_json::to_value(
            crate::protocol::ToolResult::new(Some("c1"), "read", "ok", None, false)
                .with_timing(1_700_000_002, 25),
        )
        .unwrap();
        assert_eq!(result["at"], 1_700_000_002);
        assert_eq!(result["duration_ms"], 25);
        let retry = serde_json::to_value(
            crate::protocol::Retry::seconds("rate limited", 1, 3, 2).with_at(1_700_000_003),
        )
        .unwrap();
        assert_eq!(retry["at"], 1_700_000_003);
    }

    #[tokio::test]
    async fn request_events_report_start_ttft_duration_and_usage_from_a_streaming_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // A minimal Anthropic-shaped SSE server: headers, then a short pause,
        // then the streamed events in two chunks.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            let head =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let events = concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":4,\"cache_creation_input_tokens\":2}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n"
            );
            socket.write_all(events.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let tail = concat!(
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            );
            socket.write_all(tail.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
        });

        let settings = Settings::parse(&format!(
            r#"{{"providers":{{"test":{{"protocol":"anthropic","base_url":"http://{}","api_key":"test-key"}}}},"model":"test/model"}}"#,
            addr
        ))
        .unwrap();
        let providers = Providers::from_parts(&settings, &|_: &str| None).unwrap();
        let client = crate::llm::Client::new(providers).unwrap();
        let mut agent = Agent::new(client, ToolRegistry::new(), "system");
        agent.set_git_status(false);
        agent.git_status = false;
        let mut observer = TimingRecorder::default();
        agent
            .run_turn(
                vec![json!({"type": "text", "text": "hello"})],
                &mut observer,
            )
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(observer.starts.len(), 1);
        assert_eq!(observer.requests.len(), 1);
        let (request, model, duration_ms, ttft_ms, usage, error) = &observer.requests[0];
        assert_eq!(*request, 1);
        assert_eq!(model, "test/model");
        assert!(error.is_none());
        // The server pauses 20ms before its first bytes and again before
        // the tail: duration covers the whole stream, ttft only the start.
        assert!(*ttft_ms.as_ref().unwrap() >= 15, "{ttft_ms:?}");
        assert!(
            *duration_ms >= *ttft_ms.as_ref().unwrap(),
            "{duration_ms} vs {ttft_ms:?}"
        );
        let usage = usage.expect("the response reported usage");
        assert_eq!(usage.input_tokens, 18);
        assert_eq!(usage.cache_read_tokens, 4);
        assert_eq!(usage.cache_write_tokens, 2);
        assert_eq!(usage.output_tokens, 5);
        assert!(observer.starts[0] <= crate::protocol::unix_now());
    }

    #[test]
    fn conversation_from_slices_archived_and_active_messages_and_tracks_rewrites() {
        let mut agent = make_agent(ToolRegistry::new());
        let user = |text: &str| Message::user(vec![json!({"type":"text","text":text})]);
        agent.archived_messages = vec![user("archived")];
        agent.messages = vec![
            Message::user(vec![
                json!({"type":"tool_result","tool_use_id":"t1","content":"short"}),
            ]),
            Message {
                role: "assistant",
                content: vec![json!({"type":"text","text":"done"})],
                source: None,
                at: None,
            },
        ];
        agent.full_results.insert(
            (0, 0),
            json!("long original body that is restored in the saved view"),
        );
        let json = |messages: &[Message]| -> Vec<Value> {
            messages.iter().map(crate::session::message_json).collect()
        };
        let all = agent.conversation();
        assert_eq!(all.len(), 3);
        assert_eq!(agent.round_len(), 3);
        assert_eq!(json(&agent.conversation_from(0)), json(&all));
        assert_eq!(json(&agent.conversation_from(1)), json(&all[1..]));
        assert_eq!(json(&agent.conversation_from(2)), json(&all[2..]));
        assert_eq!(agent.conversation_from(99).len(), 0);

        let before = agent.round_epoch();
        agent.saved_prefix = 5;
        agent.mark_history_rewritten();
        assert_eq!(agent.saved_prefix, 0);
        assert_eq!(agent.round_epoch(), before + 1);
    }

    #[test]
    fn canonical_keys_ignore_object_key_order() {
        let a = read_cache_key("grep", &json!({"pattern": "x", "path": "src"}));
        let b = read_cache_key("grep", &json!({"path": "src", "pattern": "x"}));
        assert_eq!(a, b);
        assert_ne!(
            a,
            read_cache_key("glob", &json!({"pattern": "x", "path": "src"}))
        );
    }
}
