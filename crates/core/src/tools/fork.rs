//! `fork_session`: copies a conversation into a new saved session, without
//! starting a turn in it. The user can continue the fork later from
//! `/resume` or the desktop app.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Tool, ToolOutput, parse_input};
use crate::llm::Message;
use crate::session::{Meta, Store};

pub const NAME: &str = "fork_session";

/// What a fork starts from when `session_id` is omitted: the running
/// conversation's saved metadata and its completed history.
#[derive(Clone)]
pub struct Source {
    pub store: Store,
    pub meta: Meta,
    pub messages: Vec<Message>,
}

tokio::task_local! {
    static CURRENT: Option<Arc<Source>>;
}

/// Runs `future`, a tool call of the running conversation, so `fork_session`
/// can fork that conversation.
pub async fn scope<F: Future>(source: Option<Arc<Source>>, future: F) -> F::Output {
    CURRENT.scope(source, future).await
}

fn current() -> Option<Arc<Source>> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    /// Id or unique prefix of a saved session; absent forks this one.
    session_id: Option<String>,
}

/// The `fork_session` tool.
pub struct ForkSessionTool;

#[async_trait]
impl Tool for ForkSessionTool {
    fn access(&self, _input: &Value) -> super::scheduling::Access {
        super::scheduling::Access::Concurrent
    }

    fn normalize_input(&self, input: &mut Map<String, Value>) {
        crate::tools::rename(input, "thread_id", "session_id");
    }

    fn name(&self) -> &str {
        NAME
    }

    fn returns(&self) -> &str {
        "{session_id: string, title: string, messages: number}"
    }

    fn description(&self) -> &str {
        "Only when the user asks to fork, branch or duplicate a conversation, save an independent copy \
         without starting a turn. The current conversation contributes only completed turns. The copy keeps \
         the source's messages, model, tool mode and working directory and appears in /resume with a new id and (fork) title."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "The saved session to fork, by id or unique prefix. Omit to fork this conversation."
                }
            },
            "additionalProperties": false
        })
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let input: Input = parse_input!(input);
        let current = current();
        let (store, source_meta, messages) = match input.session_id.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() => {
                if let Some(current) = &current
                    && current.meta.id == id
                {
                    (
                        current.store.clone(),
                        current.meta.clone(),
                        current.messages.clone(),
                    )
                } else {
                    let Some(store) = current
                        .as_ref()
                        .map(|c| c.store.clone())
                        .or_else(Store::default_location)
                    else {
                        return ToolOutput::error("no home directory to find saved sessions in");
                    };
                    match store.load(id) {
                        Ok((meta, messages)) => (store, meta, messages),
                        Err(e) => return ToolOutput::error(format!("{e:#}")),
                    }
                }
            }
            _ => {
                let Some(current) = current else {
                    return ToolOutput::error(
                        "fork_session can fork only a saved session here; pass session_id, or call it from a CLI or web conversation to fork this one",
                    );
                };
                (
                    current.store.clone(),
                    current.meta.clone(),
                    current.messages.clone(),
                )
            }
        };
        if messages.is_empty() {
            return ToolOutput::error(
                "Nothing to fork yet: the conversation has no completed turns",
            );
        }
        let source_id = source_meta.id.clone();
        let meta = crate::session::fork_meta(&source_meta, source_meta.cwd.clone(), messages.len());
        if let Err(e) = store.save(&meta, &messages) {
            return ToolOutput::error(format!("Could not save the forked session: {e:#}"));
        }
        let title = if meta.title.is_empty() {
            "(untitled)"
        } else {
            meta.title.as_str()
        };
        ToolOutput::ok(format!(
            "Forked session {source_id} into a new session {} (\"{title}\", {} messages, saved for {}). \
             No turn has started in it; the user can continue it with `/resume {}` or from the session list.",
            meta.id, meta.messages, meta.cwd, meta.id
        )).with_value(json!({
            "session_id": meta.id,
            "source_session_id": source_id,
            "title": meta.title,
            "messages": meta.messages,
            "cwd": meta.cwd,
        }))
    }
}
