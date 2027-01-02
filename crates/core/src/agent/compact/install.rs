//! Install a successful checkpoint without modifying the retained messages.
use super::{Agent, Message};
use serde_json::{Value, json};

impl Agent {
    /// Puts `content` in place of the first `count` messages, which move to
    /// the archive, and resets what referred to them.
    pub(super) fn replace_history(&mut self, count: usize, content: Vec<Value>) {
        let loaded = super::super::deferred::loaded(&self.messages[..count]);
        let rest = self.messages.split_off(count);
        let base = self.archived_messages.len();
        if self.checkpoints {
            self.history.rebase(base, count, self.turn_start);
        }
        if let Some(previous) = self.active_compaction.take() {
            previous.attach(&mut self.messages);
        }
        self.archived_messages.append(&mut self.messages);
        for ((m, b), body) in std::mem::take(&mut self.full_results) {
            if m < count {
                self.archived_messages[base + m].content[b]["content"] = body;
            } else {
                self.full_results.insert((m - count + 1, b), body);
            }
        }
        self.trimmed_to = self.trimmed_to.saturating_sub(count).saturating_add(1);
        // A cached read names the original result. Keep it only while
        // that result still exists in the active conversation.
        let retained: std::collections::HashSet<_> = rest
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|b| b["tool_use_id"].as_str())
            .collect();
        self.read_cache
            .get_mut()
            .unwrap()
            .retain(|_, call| retained.contains(call.result_id.as_str()));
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
        if let Some(text) = self.mode_notice() {
            self.messages[0]
                .content
                .push(json!({"type": "text", "text": text}));
        }
        self.messages.extend(rest);
        self.mark_history_rewritten();
        self.context = None;
        self.session_start = Some("compact");
        if let Some(start) = self.turn_start {
            self.turn_compacted |= start < count;
            self.turn_start = Some(start.saturating_sub(count) + 1);
        }
    }
}
