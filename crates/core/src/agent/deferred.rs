//! Deferring tools behind `tool_search`: whether a conversation does, and
//! what the model is told about the tools it can load.
//!
//! A conversation decides once, before its first request: it defers the
//! tools that may be deferred (MCP tools) when the provider can, and their
//! definitions would take at least a tenth of the context window. The
//! decision holds for the rest of the conversation, so the tool list, and
//! with it the prompt cache, stays as it is. The model is told the deferred
//! tools' names in a `<deferred-tools>` message, again whenever they change
//! and after a compaction; which ones it was told about last is read back
//! from the history.

use serde_json::{Value, json};

use super::Agent;
use crate::llm::{Message, ToolDef};
use crate::tools::tool_search::{self, ToolSearchTool};

pub(super) const NOTICE_START: &str = "<deferred-tools>";
const NOTICE_END: &str = "</deferred-tools>";
/// Tools are deferred once their definitions would take this share of the
/// context window.
const MIN_PERCENT: u64 = 10;

const INTRO: &str = "These tools are deferred: only their names are here, not their descriptions or input schemas. \
Load the ones you need with tool_search before calling them, by name (\"select:<name>[,<name>...]\") or by keywords.";
const CHANGED: &str = "The deferred tools changed; these are the ones there are now. Load the ones you need with \
tool_search before calling them, by name (\"select:<name>[,<name>...]\") or by keywords.";

impl Agent {
    /// Registers `tool_search` with the deferred tools if this conversation
    /// defers them, deciding so before its first request. Returns what the
    /// model is to be told about them, if it was not told yet; `loaded`
    /// are tools it loaded before a compaction, to load again.
    pub(super) fn sync_tool_search(&mut self, loaded: &[String]) -> Option<Value> {
        let deferred = self.tools.deferrable();
        let told = told(&self.messages);
        let (client, window) = (&self.client, self.context_window());
        let on = *self.tool_search.get_or_insert_with(|| {
            told.is_some()
                || (client.tool_search()
                    && !deferred.is_empty()
                    && worth_deferring(&deferred, window))
        });
        // Retaining the registry rebuilds Code Mode and loses all JS state.
        // Only change it when the search tool actually enters or leaves.
        // A replacement registry carries its own deferred definitions.
        let installed = self.tools.get(tool_search::NAME).is_some();
        if !on || deferred.is_empty() {
            if installed {
                self.tools.retain(|t| t.name() != tool_search::NAME);
            }
            if !on {
                return None;
            }
        } else if !installed {
            self.tools.register(ToolSearchTool::new(&deferred));
            self.tools.renew_code();
        }
        let names: Vec<&str> = deferred.iter().map(|d| d.name.as_str()).collect();
        match &told {
            Some(told) if told.iter().eq(&names) => None,
            None if names.is_empty() => None,
            _ => Some(notice(
                if told.is_some() { CHANGED } else { INTRO },
                &names,
                loaded,
            )),
        }
    }
}

/// Whether the definitions of `deferred` would take enough of a context
/// window of `window` tokens to defer them.
fn worth_deferring(deferred: &[ToolDef], window: u64) -> bool {
    let bytes: usize = deferred
        .iter()
        .map(|t| t.name.len() + t.description.len() + t.input_schema.to_string().len())
        .sum();
    // About four bytes a token.
    bytes as u64 / 4 >= window / 100 * MIN_PERCENT
}

fn notice(intro: &str, names: &[&str], loaded: &[String]) -> Value {
    let mut text = format!("{NOTICE_START}\n{intro}");
    if !loaded.is_empty() {
        text.push_str(&format!(
            "\n\nYou loaded these before the conversation was compacted; load them again to call them: {}.",
            loaded.join(", ")
        ));
    }
    if !names.is_empty() {
        text.push_str(&format!("\n\n{}", names.join("\n")));
    }
    json!({"type": "text", "text": format!("{text}\n{NOTICE_END}")})
}

/// The deferred tools the model was last told about in `messages`, if any.
fn told(messages: &[Message]) -> Option<Vec<String>> {
    let text = messages
        .iter()
        .rev()
        .filter(|m| m.role == "user")
        .flat_map(|m| m.content.iter().rev())
        .filter_map(|b| b["text"].as_str())
        .find_map(|t| t.strip_prefix(NOTICE_START))?;
    let body = text.split(NOTICE_END).next().unwrap_or_default();
    // The names are the last paragraph, one per line; the intro has spaces.
    let last = body.rsplit("\n\n").next().unwrap_or_default();
    Some(
        last.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.contains(char::is_whitespace))
            .map(String::from)
            .collect(),
    )
}

/// The tools `tool_search` loaded in `messages`.
pub(super) fn loaded(messages: &[Message]) -> Vec<String> {
    let mut names: Vec<String> = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| b["type"] == "tool_result")
        .filter_map(|b| b["content"].as_array())
        .flatten()
        .filter(|b| b["type"] == "tool_reference")
        .filter_map(|b| b["tool_name"].as_str().map(String::from))
        .collect();
    names.sort();
    names.dedup();
    names
}
