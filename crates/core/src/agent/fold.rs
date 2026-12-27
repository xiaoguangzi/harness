//! What keeps repeated tool output from filling the context between
//! compactions: a result the model already has is replaced by a reference to
//! it, and old copies of other sessions' logs are shortened.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::Agent;
use crate::llm::Message;

/// Only plain successful text is eligible here. Never discard error recovery
/// information, tool references, hooks or directory instructions. Media
/// results are handled separately by [`output_media_fingerprint`].
pub(super) fn output_text(block: &Value) -> Option<&str> {
    if block["type"] != "tool_result" || block["is_error"] == true {
        return None;
    }
    let text = block["content"].as_str()?;
    (text.len() >= 2048 && !text.contains("<hook-feedback") && !text.contains("<agents-md"))
        .then_some(text)
}

fn is_media(block: &Value) -> bool {
    matches!(block["type"].as_str(), Some("image" | "document"))
}

/// A stable fingerprint of a successful result whose content is an array
/// carrying image or document blocks. Equal fingerprints mean the model is
/// being shown the same media again (possibly alongside the same text).
fn output_media_fingerprint(block: &Value) -> Option<String> {
    if block["type"] != "tool_result" || block["is_error"] == true {
        return None;
    }
    let items = block["content"].as_array()?;
    let media: Vec<&Value> = items.iter().filter(|b| is_media(b)).collect();
    if media.is_empty() {
        return None;
    }
    let bytes = serde_json::to_vec(&media).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

/// What to call the media in a folded reference.
fn media_noun(content: &Value) -> &'static str {
    let (mut image, mut document) = (false, false);
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("image") => image = true,
            Some("document") => document = true,
            _ => {}
        }
    }
    match (image, document) {
        (true, true) => "image/document media",
        (false, true) => "document",
        _ => "image",
    }
}

enum Seen<'a> {
    Text(&'a str, &'a str),
    Media(String, Value, &'a str),
}

pub(super) fn output_name<'a>(previous: &'a Message, block: &Value) -> Option<&'a str> {
    let id = block["tool_use_id"].as_str()?;
    let call = previous
        .content
        .iter()
        .find(|c| c["type"] == "tool_use" && c["id"] == id)?;
    call["name"].as_str()
}

/// Recognize a plain numbered read (including a script's view), keeping
/// its pagination footer separate. Never collapse mixed script output.
fn numbered_excerpt(text: &str) -> Option<(&str, &str, usize, usize)> {
    let (lines, footer) = match text.rfind("\n... [showing lines ") {
        Some(i) if !text[i + 1..].trim_end().contains('\n') => text.split_at(i),
        _ => (text.trim_end_matches('\n'), ""),
    };
    let mut first = 0;
    let mut last = 0usize;
    for line in lines.lines() {
        let n = line.split_once('\t')?.0.trim().parse::<usize>().ok()?;
        if n == 0 || (last != 0 && Some(n) != last.checked_add(1)) {
            return None;
        }
        if first == 0 {
            first = n;
        }
        last = n;
    }
    (first != 0).then_some((lines, footer, first, last))
}

impl Agent {
    /// At a turn boundary only, bound old copies of other sessions' tool
    /// logs. Keep their prompts, replies and calls, and retain the original
    /// result in the viewing/saving history. Never rewrite the current turn.
    pub(super) fn trim_session_snapshots(&mut self) -> usize {
        self.trimmed_to = self.trimmed_to.max(self.messages.len().saturating_sub(12));
        self.trim_snapshots_again()
    }

    /// Repeats the trimming up to the boundary the last turn used. A reload
    /// brings the original bodies back; without this the next auxiliary
    /// request would differ from what the provider has cached.
    pub(super) fn trim_snapshots_again(&mut self) -> usize {
        let mut saved = 0;
        let end = self.trimmed_to.min(self.messages.len());
        for m in 1..end {
            let (history, rest) = self.messages.split_at_mut(m);
            let calls = &history[m - 1].content;
            for (b, block) in rest[0].content.iter_mut().enumerate() {
                let Some(text) = output_text(block) else {
                    continue;
                };
                if text.len() < 32_768
                    || self.full_results.contains_key(&(m, b))
                    || !calls.iter().any(|c| {
                        c["type"] == "tool_use"
                            && c["name"] == "session_read"
                            && c["input"]["full"] == true
                            && c["id"] == block["tool_use_id"]
                    })
                {
                    continue;
                }
                let Ok(mut snapshot) = serde_json::from_str::<Value>(text) else {
                    continue;
                };
                let Some(messages) = snapshot["messages"].as_array_mut() else {
                    continue;
                };
                let mut changed = false;
                for message in messages {
                    let Some(content) = message["content"].as_array_mut() else {
                        continue;
                    };
                    for result in content {
                        if let Some(body) = output_text(result) {
                            result["content"] = Value::String(crate::tools::truncate(body, 1536));
                            changed = true;
                        }
                    }
                }
                if !changed {
                    continue;
                }
                snapshot["note"] = json!(
                    "Older nested tool outputs shortened. Use session_read with full=true for the latest snapshot."
                );
                let short = snapshot.to_string();
                if short.len() + 8192 >= text.len() {
                    continue;
                }
                saved += text.len() - short.len();
                let original = std::mem::replace(&mut block["content"], Value::String(short));
                self.full_results.insert((m, b), original);
            }
        }
        if saved > 0 {
            self.context = None;
        }
        saved
    }

    /// Compare actual outputs, never assume a repeated command is safe to
    /// skip. No earlier request changes, keeping its cache prefix intact.
    /// Folded results stay folded: no original body is kept for replay, so
    /// later requests see the reference too.
    pub(super) fn fold_repeated_results(&mut self) {
        let m = self.messages.len() - 1;
        let (prior, latest) = self.messages.split_at_mut(m);
        let Some(calls) = prior.last() else { return };
        let latest_has_media = latest[0]
            .content
            .iter()
            .any(|b| output_media_fingerprint(b).is_some());
        if !latest_has_media && !latest[0].content.iter().any(|b| output_text(b).is_some()) {
            return;
        }
        let seen: Vec<_> = prior
            .iter()
            .rev()
            .take(32)
            .flat_map(|msg| &msg.content)
            .filter_map(|block| {
                let id = block["tool_use_id"].as_str()?;
                if let Some(text) = output_text(block) {
                    return Some(Seen::Text(text, id));
                }
                let fingerprint = output_media_fingerprint(block)?;
                Some(Seen::Media(fingerprint, block["content"].clone(), id))
            })
            .collect();
        for block in latest[0].content.iter_mut() {
            let Some(name @ ("read" | "grep" | "glob" | "code" | "bash")) =
                output_name(calls, block)
            else {
                continue;
            };
            if let Some(fingerprint) = output_media_fingerprint(block) {
                let Some(Seen::Media(_, content, id)) = seen
                    .iter()
                    .find(|s| matches!(s, Seen::Media(f, _, _) if *f == fingerprint))
                else {
                    continue;
                };
                block["content"] = json!(format!(
                    "[Same {} as tool result {id} above. Reuse that view.]",
                    media_noun(content)
                ));
                continue;
            }
            let Some(text) = output_text(block) else {
                continue;
            };
            let note = if let Some(id) = seen.iter().find_map(|s| match s {
                Seen::Text(other, id) if *other == text => Some(*id),
                _ => None,
            }) {
                format!("[Same output as tool result {id} above. Reuse that text.]")
            } else if matches!(name, "read" | "code")
                && let Some((lines, footer, first, last)) = numbered_excerpt(text)
                && let Some(id) = seen.iter().find_map(|s| match s {
                    Seen::Text(other, id)
                        if other.match_indices(lines).any(|(i, _)| {
                            let end = i + lines.len();
                            (i == 0 || other.as_bytes()[i - 1] == b'\n')
                                && (end == other.len() || other.as_bytes()[end] == b'\n')
                        }) =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
            {
                format!(
                    "[Lines {first}-{last} are identical to tool result {id} above. Reuse those lines.]{footer}"
                )
            } else {
                continue;
            };
            block["content"] = json!(note);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Providers;
    use crate::settings::Settings;
    use crate::tools::{FileTracker, ToolRegistry};

    fn agent(files: FileTracker) -> Agent {
        let settings = Settings::parse(
            r#"{"providers":{"test":{"protocol":"anthropic","base_url":"http://127.0.0.1:9","api_key":"test-key"}},"model":"test/model"}"#,
        )
        .unwrap();
        let providers = Providers::from_parts(&settings, &|_: &str| None).unwrap();
        let client = crate::llm::Client::new(providers).unwrap();
        let tools = ToolRegistry::new().tap_files(files);
        Agent::new(client, tools, "system")
    }

    trait TapFiles {
        fn tap_files(self, files: FileTracker) -> Self;
    }
    impl TapFiles for ToolRegistry {
        fn tap_files(mut self, files: FileTracker) -> Self {
            self.track_files(&files);
            self
        }
    }

    fn tool_use(id: &str, name: &str) -> Value {
        json!({"type":"tool_use","id":id,"name":name,"input":{}})
    }

    fn tool_result(id: &str, content: Value) -> Value {
        json!({"type":"tool_result","tool_use_id":id,"content":content,"is_error":false})
    }

    fn media(data: &str) -> Value {
        json!([{"type":"image","source":{"type":"base64","media_type":"image/png","data":data}}])
    }

    #[test]
    fn old_session_snapshots_shrink_only_in_model_context() {
        let mut agent = agent(FileTracker::default());
        let snapshot =
            json!({"messages":[{"content":[tool_result("nested",json!("日志".repeat(12000)))]},
            {"content":[{"type":"text","text":"keep this answer"}]}]})
            .to_string();
        let mut call = tool_use("s", "session_read");
        call["input"]["full"] = json!(true);
        agent.messages.push(Message::user(vec![call]));
        agent
            .messages
            .push(Message::user(vec![tool_result("s", json!(snapshot))]));
        assert_eq!(agent.trim_session_snapshots(), 0);
        for _ in 0..12 {
            agent.messages.push(Message::user(vec![]));
        }
        assert!(agent.trim_session_snapshots() > 60000);
        assert!(
            agent.messages[1].content[0]["content"]
                .as_str()
                .unwrap()
                .contains("keep this answer")
        );
        assert_eq!(agent.conversation()[1].content[0]["content"], snapshot);
        assert_eq!(agent.trim_session_snapshots(), 0);
    }

    #[test]
    fn a_reload_trims_the_same_snapshots_as_the_last_turn() {
        let mut agent = agent(FileTracker::default());
        let snapshot =
            json!({"messages":[{"content":[tool_result("nested",json!("log ".repeat(12000)))]}]})
                .to_string();
        let mut call = tool_use("s", "session_read");
        call["input"]["full"] = json!(true);
        agent.messages.push(Message::user(vec![call]));
        agent
            .messages
            .push(Message::user(vec![tool_result("s", json!(snapshot))]));
        for _ in 0..12 {
            agent.messages.push(Message::user(vec![]));
        }
        assert!(agent.trim_session_snapshots() > 0);
        let sent = agent.messages[1].content.clone();
        let saved = agent.conversation();
        agent.unload();
        agent.reload(saved);
        assert_eq!(agent.messages[1].content, sent);
        assert_eq!(agent.conversation()[1].content[0]["content"], snapshot);
    }

    #[test]
    fn folds_repeated_media_results_and_never_replays_the_original() {
        let mut agent = agent(FileTracker::default());
        let body = media("AAAA");
        agent
            .messages
            .push(Message::user(vec![tool_use("read_1", "read")]));
        agent
            .messages
            .push(Message::user(vec![tool_result("read_1", body.clone())]));
        agent
            .messages
            .push(Message::user(vec![tool_use("read_2", "code")]));
        agent
            .messages
            .push(Message::user(vec![tool_result("read_2", body.clone())]));
        agent.fold_repeated_results();

        let folded = agent.messages[3].content[0]["content"].as_str().unwrap();
        assert!(
            folded.contains("Same image as tool result read_1"),
            "{folded}"
        );
        // No body is kept for the folded result: replay shows the reference.
        assert!(agent.full_results.is_empty());
        let tail = agent.conversation_tail(0);
        assert_eq!(tail[3].content[0]["content"], json!(folded));
    }

    #[test]
    fn folds_numbers_from_code_output_and_documents() {
        let mut agent = agent(FileTracker::default());
        let numbered = (1..=80)
            .map(|i| format!("{i:>6}\tline {i} {}\n", "x".repeat(40)))
            .collect::<String>();
        let doc = json!([{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"BBBB"}}]);
        agent.messages.push(Message::user(vec![
            tool_use("v1", "code"),
            tool_use("p1", "code"),
        ]));
        agent.messages.push(Message::user(vec![
            tool_result("v1", json!(numbered)),
            tool_result("p1", doc.clone()),
        ]));
        agent.messages.push(Message::user(vec![
            tool_use("v2", "read"),
            tool_use("p2", "read"),
        ]));
        agent.messages.push(Message::user(vec![
            tool_result("v2", json!(numbered)),
            tool_result("p2", doc.clone()),
        ]));
        agent.fold_repeated_results();

        let lines = agent.messages[3].content[0]["content"].as_str().unwrap();
        assert!(
            lines.contains("Same output as tool result v1")
                || lines.contains("Lines 1-80 are identical to tool result v1"),
            "{lines}"
        );
        let document = agent.messages[3].content[1]["content"].as_str().unwrap();
        assert!(
            document.contains("Same document as tool result p1"),
            "{document}"
        );
    }
}
