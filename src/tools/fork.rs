//! `fork_session`: copies a conversation into a new saved session, without
//! starting a turn in it. The user can continue the fork later from
//! `/resume`, the web UI or the desktop app.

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

    fn name(&self) -> &str { NAME }

    fn description(&self) -> &str {
        "Fork a conversation into a new independent saved session without starting a turn in it, so it \
         can be continued separately later. Call it only when the user asks to fork, branch or duplicate \
         a conversation. Omit session_id to fork this conversation: its completed turns before this \
         one are copied, not the turn being answered now. Pass a saved session's id or unique prefix to \
         fork that saved conversation instead (it keeps the source's working directory). The copy keeps \
         the source's messages and model, gets its own id and a `(fork)` title, and appears in /resume \
         and the saved-session list; the source is left untouched."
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
        let input: Input = match parse_input(input) { Ok(i) => i, Err(e) => return e };
        let current = current();
        let (store, source_meta, messages) = match input.session_id.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() => {
                if let Some(current) = &current && current.meta.id == id {
                    (current.store.clone(), current.meta.clone(), current.messages.clone())
                } else {
                    let Some(store) = current.as_ref().map(|c| c.store.clone()).or_else(Store::default_location) else {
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
                (current.store.clone(), current.meta.clone(), current.messages.clone())
            }
        };
        if messages.is_empty() {
            return ToolOutput::error("Nothing to fork yet: the conversation has no completed turns");
        }
        let source_id = source_meta.id.clone();
        let meta = crate::session::fork_meta(&source_meta, source_meta.cwd.clone(), messages.len());
        if let Err(e) = store.save(&meta, &messages) {
            return ToolOutput::error(format!("Could not save the forked session: {e:#}"));
        }
        let title = if meta.title.is_empty() { "(untitled)" } else { meta.title.as_str() };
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn messages() -> Vec<Message> {
        vec![
            Message::user(vec![json!({"type": "text", "text": "first"})]),
            Message {
                role: "assistant",
                content: vec![json!({"type": "text", "text": "answer"})],
                source: Some("gw/main".into()),
            },
        ]
    }

    fn source(store: &Store, id: &str, title: &str, messages: Vec<Message>) -> Option<Arc<Source>> {
        Some(Arc::new(Source {
            store: store.clone(),
            meta: Meta {
                id: id.into(),
                cwd: "/project".into(),
                title: title.into(),
                model: "gw/main".into(),
                created: 10,
                updated: 20,
                messages: messages.len(),
                elapsed: 7,
            },
            messages,
        }))
    }

    #[tokio::test]
    async fn forks_this_conversation_without_starting_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let out = scope(source(&store, "source-id", "work", messages()), ForkSessionTool.run(json!({}))).await;
        assert!(!out.is_error, "{}", out.content);
        let sessions = store.list("/project");
        assert_eq!(sessions.len(), 1);
        let meta = &sessions[0];
        assert_ne!(meta.id, "source-id");
        assert_eq!(meta.title, "work (fork)");
        assert_eq!((meta.model.as_str(), meta.messages, meta.elapsed), ("gw/main", 2, 0));
        assert!(out.content.contains(&meta.id) && out.content.contains("No turn has started"), "{}", out.content);
        let (_, loaded) = store.load(&meta.id).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!((loaded[1].role, loaded[1].source.as_deref()), ("assistant", Some("gw/main")));
        // The source is left as it was (and was not saved by the fork).
        assert!(store.load("source-id").is_err());
    }

    #[tokio::test]
    async fn forks_another_saved_session_by_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        store
            .save(
                &Meta {
                    id: "20261219-100000-aaaa".into(),
                    cwd: "/other".into(),
                    title: "old task".into(),
                    model: "gw/old".into(),
                    created: 1,
                    updated: 2,
                    messages: 2,
                    elapsed: 0,
                },
                &messages(),
            )
            .unwrap();
        let out = scope(
            source(&store, "current-id", "current", messages()),
            ForkSessionTool.run(json!({"session_id": "20261219"})),
        )
        .await;
        assert!(!out.is_error, "{}", out.content);
        let sessions = store.list("/other");
        assert_eq!(sessions.len(), 2);
        let fork = sessions.iter().find(|m| m.id.starts_with("20261219") && m.id != "20261219-100000-aaaa").unwrap();
        assert_eq!((fork.title.as_str(), fork.model.as_str(), fork.messages), ("old task (fork)", "gw/old", 2));
        assert_eq!(store.load(&fork.id).unwrap().1.len(), 2);
    }

    #[tokio::test]
    async fn reports_errors_for_unknown_ids_empty_history_and_missing_context() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let out = scope(source(&store, "s", "t", messages()), ForkSessionTool.run(json!({"session_id": "nope"}))).await;
        assert!(out.is_error && out.content.contains("no saved session"), "{}", out.content);
        let out = scope(source(&store, "s", "t", vec![]), ForkSessionTool.run(json!({}))).await;
        assert!(out.is_error && out.content.contains("no completed turns"), "{}", out.content);
        let out = ForkSessionTool.run(json!({})).await;
        assert!(out.is_error && out.content.contains("session_id"), "{}", out.content);
    }

    #[tokio::test]
    async fn an_agent_call_forks_only_the_completed_turns_before_the_running_one() {
        use crate::agent::mock::gateway;
        use crate::agent::{Agent, tests::Notices};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let rec = crate::session::Recorder::new(store.clone(), "/project".into());
        rec.set_title("original");
        let (client, _requests) = gateway(move |n| match n {
            0 => (vec![json!({"type": "text", "text": "noted"})], "end_turn", 10),
            1 => (vec![json!({"type": "tool_use", "id": "f1", "name": "fork_session", "input": {}})], "tool_use", 10),
            2 => (vec![json!({"type": "text", "text": "forked"})], "end_turn", 10),
            _ => (vec![json!({"type": "text", "text": "ok"})], "end_turn", 10),
        })
        .await;
        let mut tools = super::super::ToolRegistry::new();
        tools.register(ForkSessionTool);
        let mut agent = Agent::new(client, tools, "sys");
        agent.set_autosave(Some(rec.autosave()));
        agent.run_turn(vec![json!({"type": "text", "text": "remember X"})], &mut Notices::default()).await.unwrap();
        agent.run_turn(vec![json!({"type": "text", "text": "fork this"})], &mut Notices::default()).await.unwrap();
        let sessions = store.list("/project");
        assert_eq!(sessions.len(), 2, "{sessions:?}");
        let source = sessions.iter().find(|m| m.id == rec.meta().id).unwrap();
        let fork = sessions.iter().find(|m| m.id != rec.meta().id).unwrap();
        // The source was autosaved after the tool round; the fork has only
        // the two messages of the completed first turn.
        assert_eq!((source.messages, fork.messages), (5, 2));
        assert_eq!(fork.title, "original (fork)");
        let (_, forked) = store.load(&fork.id).unwrap();
        assert!(forked[0].content.iter().any(|b| b["text"] == "remember X"), "{:?}", forked[0]);
        assert!(forked[1].content.iter().any(|b| b["text"] == "noted"), "{:?}", forked[1]);
    }

    #[test]
    fn fork_title_marks_the_fork_within_the_header_limit() {
        assert_eq!(crate::session::fork_title("work"), "work (fork)");
        assert_eq!(crate::session::fork_title(""), "");
        let long = crate::session::fork_title(&"x".repeat(100));
        assert_eq!(long.chars().count(), 80);
        assert!(long.ends_with(" (fork)"));
    }
}
