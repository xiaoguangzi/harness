//! Compaction: before the conversation outgrows the model's context window,
//! the model summarizes it, and a short handoff replaces the history.
//!
//! - this file: when to compact, and swapping the history
//! - `summary.rs`: the summarization request, which reuses the prompt cache
//! - `handoff.rs`: what replaces the history, and how much of it
//! - `size.rs`: token estimates

mod handoff;
mod size;
mod summary;

use std::time::Instant;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{Agent, Observer, RequestPrefix};
use crate::llm::{Message, ToolDef, Usage};

pub use handoff::is_compacted;
use handoff::is_summary;
pub(super) use summary::{is_context_overflow, with_instruction};

/// The cost of building the checkpoint. The next model call has its own usage.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Compaction {
    pub before: u64,
    pub after: u64,
    pub trigger: String,
    pub duration_ms: u64,
    pub overflow_retries: u32,
    pub usage: Option<Usage>,
    /// When the compaction began, Unix seconds. Absent in older saved records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

impl Compaction {
    pub fn event(&self) -> Value {
        let mut event = json!(self);
        event["type"] = json!("compact");
        event
    }

    /// Only viewing copies carry accounting data. Never put it in the
    /// model input, even on the first request after a restart.
    pub(super) fn attach(&self, messages: &mut [Message]) {
        if let Some(block) = messages
            .first_mut()
            .and_then(|m| m.content.iter_mut().find(|b| is_summary(b)))
        {
            block["harness_compaction"] = json!(self);
        }
    }

    pub fn saved(message: &Message) -> Option<Self> {
        let block = message.content.iter().find(|b| is_summary(b))?;
        serde_json::from_value(block.get("harness_compaction")?.clone()).ok()
    }

    pub(super) fn extract(message: &mut Message) -> Option<Self> {
        let block = message.content.iter_mut().find(|b| is_summary(b))?;
        serde_json::from_value(block.as_object_mut()?.remove("harness_compaction")?).ok()
    }

    fn add_usage(&mut self, usage: &Usage) {
        let total = self.usage.get_or_insert_with(Usage::default);
        total.input_tokens += usage.input_tokens;
        total.cache_read_tokens += usage.cache_read_tokens;
        total.cache_write_tokens += usage.cache_write_tokens;
        total.output_tokens += usage.output_tokens;
    }
}

/// The conversation is compacted once the next request would leave less
/// than `max_tokens` of the context window for the response, plus this
/// share of the window for what the token estimate misses.
const MARGIN_PERCENT: u64 = 5;
/// DeepSeek sessions are compacted well below the provider's hard window,
/// but later while the cache makes the growing prefix cheap to send.
const DEEPSEEK_COLD: u64 = 160_000;
const DEEPSEEK_WARM: u64 = 240_000;
/// Fewer messages than this since the last compaction means something
/// refills the context about as fast as compaction frees it.
const QUICK_REFILL: usize = 8;
/// Give up after this many quick refills in a row. A long turn that makes
/// progress may compact as often as it needs.
const MAX_QUICK_REFILLS: u32 = 3;

/// Why a compaction is due.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Due {
    /// The next request may not fit the window.
    Window,
    /// The provider said that a request did not fit.
    Overflow,
    /// It fits, but going on this way costs more than starting shorter.
    Early,
}

impl Due {
    fn name(self) -> &'static str {
        match self {
            Due::Window => "window",
            Due::Overflow => "overflow",
            Due::Early => "deepseek_long_context",
        }
    }
}

/// How automatic compaction went in the running turn.
#[derive(Default)]
pub(super) struct TurnState {
    no_early: bool,
    failed: bool,
    quick_refills: u32,
}

/// What became of an automatic compaction.
pub(super) enum Relief {
    Compacted,
    /// Vetoed by a hook, or nothing to summarize: send the request as it is.
    Kept,
    /// The summary failed; the full history is intact and may still fit.
    Failed(anyhow::Error),
}

/// What became of one attempt to compact.
enum Outcome {
    /// This many messages were replaced.
    Compacted(usize),
    Blocked,
    /// Nothing came since the last compaction, or at all.
    Nothing,
}

/// How many input tokens a request may carry before the conversation is
/// compacted: the window less room for a full response (the answer, or
/// the summary) and a margin. Never below half the window, so a
/// `max_tokens` close to the window does not make every request compact.
fn context_limit(window: u64, max_tokens: u64) -> u64 {
    window
        .saturating_sub(max_tokens + window / 100 * MARGIN_PERCENT)
        .max(window / 2)
}

fn early_threshold(usage: Usage) -> u64 {
    let warm = usage.input_tokens > 0
        && usage.cache_read_tokens >= usage.input_tokens - usage.input_tokens / 5;
    if warm { DEEPSEEK_WARM } else { DEEPSEEK_COLD }
}

impl Agent {
    /// Tokens the next request would carry: the size the last response
    /// reported plus an estimate of what was added since, or an estimate
    /// of everything when no response has been counted since the history
    /// last changed.
    pub(super) fn context_size(&self, definitions: &[ToolDef]) -> u64 {
        match self.context {
            Some((len, tokens)) if len <= self.messages.len() => {
                tokens + size::messages(&self.messages[len..])
            }
            _ => self.base_size(definitions) + size::messages(&self.messages),
        }
    }

    /// The system prompt and tools.
    fn base_size(&self, definitions: &[ToolDef]) -> u64 {
        let deferred = self.client.tool_search();
        let tool = |d: &ToolDef| match deferred && d.defer_loading {
            true => size::text(&d.name),
            false => {
                size::text(&d.name) + size::text(&d.description) + size::value(&d.input_schema)
            }
        };
        size::text(&self.system) + definitions.iter().map(tool).sum::<u64>()
    }

    fn context_limit(&self) -> u64 {
        context_limit(self.context_window(), self.client.max_tokens())
    }

    /// Whether to compact before a request of about `size` tokens.
    pub(super) fn compaction_due(
        &self,
        state: &TurnState,
        size: u64,
        phases: &mut Value,
    ) -> Option<Due> {
        if size >= self.context_limit() {
            return Some(Due::Window);
        }
        if state.no_early
            || !crate::llm::config::is_deepseek(self.model())
            || size < DEEPSEEK_COLD
            || self.messages.len() < 12
        {
            return None;
        }
        // The estimate may count thousands of reasoning tokens that the
        // gateway won't receive back: only a measured request counts.
        self.context?;
        let usage = self.last_request.as_ref()?.usage?;
        let threshold = early_threshold(usage);
        phases["checkpoint_threshold"] = json!(threshold);
        phases["checkpoint_input_tokens"] = json!(usage.input_tokens);
        if usage.input_tokens >= threshold {
            return Some(Due::Early);
        }
        phases["checkpoint_deferred"] = json!(match threshold {
            DEEPSEEK_WARM => "warm_cache",
            _ => "input_below_threshold",
        });
        None
    }

    /// Compacts the conversation now (`/compact`), outside a turn. `focus`
    /// says what the summary should keep in particular. Nothing happens
    /// to a conversation with nothing new to summarize.
    pub async fn compact(
        &mut self,
        focus: Option<&str>,
        observer: &mut dyn Observer,
    ) -> Result<()> {
        self.settle();
        let auxiliary = self.auxiliary(None);
        let outcome = self
            .compact_history("manual", focus, &auxiliary, observer)
            .await?;
        if matches!(outcome, Outcome::Nothing) {
            observer.on_compact_unneeded();
        }
        Ok(())
    }

    /// Compacts during a turn because it is `due`. `offered` is what the
    /// request about to be sent would carry. Errors end the turn: no
    /// compaction can make the request fit.
    pub(super) async fn relieve(
        &mut self,
        due: Due,
        offered: &RequestPrefix,
        state: &mut TurnState,
        observer: &mut dyn Observer,
        phases: &mut Value,
    ) -> Result<Relief> {
        phases["compact_reason"] = json!(due.name());
        let started = Instant::now();
        let relief = self.try_relieve(due, offered, state, observer).await;
        let spent = phases["compact_ms"].as_u64().unwrap_or_default();
        phases["compact_ms"] = json!(spent + started.elapsed().as_millis() as u64);
        phases["compact_applied"] = json!(matches!(relief, Ok(Relief::Compacted)));
        if !matches!(relief, Ok(Relief::Compacted)) {
            state.no_early = true;
        }
        relief
    }

    async fn try_relieve(
        &mut self,
        due: Due,
        offered: &RequestPrefix,
        state: &mut TurnState,
        observer: &mut dyn Observer,
    ) -> Result<Relief> {
        let limit = self.context_limit();
        if due != Due::Early {
            // Don't pay for a summary that cannot help.
            let kept = self.base_size(&offered.tools)
                + size::messages(&self.messages[self.messages.len() - self.pending()..]);
            if kept >= limit {
                bail!(
                    "the system prompt, tools and new message take about {kept} tokens, over the {limit} a request \
                     may carry; send less at once"
                );
            }
            if state.quick_refills >= MAX_QUICK_REFILLS {
                bail!(
                    "the context filled up again right after each of the last {MAX_QUICK_REFILLS} compactions; \
                     something the turn reads is too large for the context window"
                );
            }
        }
        let auxiliary = self.auxiliary(Some(offered));
        let replaced = match self
            .compact_history("auto", None, &auxiliary, observer)
            .await
        {
            Ok(Outcome::Compacted(replaced)) => replaced,
            Ok(Outcome::Blocked | Outcome::Nothing) => return Ok(Relief::Kept),
            // The window estimate leaves room for a whole response, so the
            // request may go through all the same. Fail the second time.
            Err(error) if due != Due::Window || !state.failed => {
                state.failed |= due == Due::Window;
                return Ok(Relief::Failed(error));
            }
            Err(error) => return Err(error),
        };
        match replaced < QUICK_REFILL {
            true => state.quick_refills += 1,
            false => state.quick_refills = 0,
        }
        let size = self.context_size(&offered.tools);
        if size >= limit {
            bail!(
                "the conversation still takes about {size} tokens after compacting, over the {limit} allowed; \
                 start a new conversation, or send less at once"
            );
        }
        Ok(Relief::Compacted)
    }

    /// 1 if the last message is a prompt not answered yet, which stays as it
    /// is after a compaction; otherwise 0.
    fn pending(&self) -> usize {
        self.messages
            .last()
            .is_some_and(|m| m.role == "user" && !has_tool_results(m) && !is_compacted(m))
            as usize
    }

    /// Asks the model for a summary of the history and replaces the history
    /// with a handoff built from it. The history changes only once the
    /// summary is in, so failing or cancelling leaves it as it was.
    async fn compact_history(
        &mut self,
        trigger: &str,
        focus: Option<&str>,
        auxiliary: &RequestPrefix,
        observer: &mut dyn Observer,
    ) -> Result<Outcome> {
        let pending = self.pending();
        let count = self.messages.len() - pending;
        // Summarizing a summary only loses detail.
        if count == 0 || (count == 1 && is_compacted(&self.messages[0])) {
            return Ok(Outcome::Nothing);
        }
        let outcome = self
            .hooks
            .pre_compact(trigger, focus.unwrap_or_default(), self.client.spec())
            .await;
        super::show_notices(&outcome, observer);
        if let Some(reason) = outcome.block.or(outcome.halt) {
            let reason = match reason.is_empty() {
                true => reason,
                false => format!(": {reason}"),
            };
            observer.on_hook(&format!(
                "A PreCompact hook kept the conversation from being compacted{reason}"
            ));
            return Ok(Outcome::Blocked);
        }
        let started = Instant::now();
        let at = crate::protocol::unix_now();
        let mut report = Compaction {
            before: self.context_size(&auxiliary.tools),
            after: 0,
            trigger: trigger.to_owned(),
            duration_ms: 0,
            overflow_retries: 0,
            usage: None,
            at: Some(at),
        };
        observer.on_compact_start_at(at);
        let summary = self
            .summarize(
                &self.messages[..count],
                focus,
                auxiliary,
                observer,
                &mut report,
            )
            .await?;
        report.duration_ms = started.elapsed().as_millis() as u64;
        let in_progress = trigger == "auto" && pending == 0;
        let content = self.handoff(count, &summary, in_progress, &auxiliary.tools);

        self.replace_history(count, content);
        report.after = self.context_size(&auxiliary.tools);
        self.active_compaction = Some(report.clone());
        // A long follow-up request should not have to complete before the
        // desktop can recover this checkpoint. The next tool save can then
        // append its tail instead of rewriting the whole history.
        if self.turn_start.is_some()
            && self
                .autosave
                .as_ref()
                .is_some_and(|store| store.supports_incremental())
        {
            self.save_round(observer);
        }
        observer.on_compaction(&report);
        observer.on_context(report.after, self.context_window());
        let outcome = self
            .hooks
            .post_compact(trigger, &summary, self.client.spec())
            .await;
        super::show_notices(&outcome, observer);
        Ok(Outcome::Compacted(count))
    }

    /// Puts `content` in place of the first `count` messages, which move to
    /// the archive, and resets what referred to them.
    fn replace_history(&mut self, count: usize, content: Vec<Value>) {
        let loaded = super::deferred::loaded(&self.messages[..count]);
        let rest = self.messages.split_off(count);
        // Only a prompt not answered yet can still be rewound to.
        if self.checkpoints {
            self.history.rebase((!rest.is_empty()).then_some(count), 1);
        }
        let base = self.archived_messages.len();
        if let Some(previous) = self.active_compaction.take() {
            previous.attach(&mut self.messages);
        }
        self.archived_messages.append(&mut self.messages);
        for ((m, b), body) in self.full_results.drain() {
            self.archived_messages[base + m].content[b]["content"] = body;
        }
        self.trimmed_to = 0;
        self.read_cache.get_mut().unwrap().clear();
        if let Some(files) = self.tools.files() {
            files.forget_notes();
        }
        self.messages.push(Message::user(content));
        // The deferred tools, and those loaded, went with the history.
        if let Some(notice) = self.sync_tool_search(&loaded) {
            self.messages[0].content.push(notice);
        }
        // So did what the model was told. A turn under way has no later
        // prompt to carry it.
        self.told_mode = None;
        self.told_advisor = None;
        let told = [self.mode_notice(), self.advisor_notice()];
        self.messages[0].content.extend(
            told.into_iter()
                .flatten()
                .map(|text| json!({"type": "text", "text": text})),
        );
        self.messages.extend(rest);
        self.saved_prefix = 0;
        self.context = None;
        self.session_start = Some("compact");
        // The system prompt and tools are still cached; the size is not of
        // this history.
        if let Some(last) = &mut self.last_request {
            last.usage = None;
        }
        // The running turn now starts after the summary; if the summary took
        // in the turn's own prompt, it has none to remove after an error.
        if self.turn_start.is_some() {
            self.turn_start = Some(1);
            self.turn_compacted |= self.messages.len() == 1;
        }
    }
}

fn has_tool_results(message: &Message) -> bool {
    message.content.iter().any(|b| b["type"] == "tool_result")
}

#[cfg(test)]
mod tests;
