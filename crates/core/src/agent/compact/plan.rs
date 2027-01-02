//! Decide what to checkpoint before making any request. The same boundary is
//! used for the model input, archive, checkpoint indices and live conversation.
use super::{Agent, Due, Message, ToolDef, has_tool_results, is_compacted, size};
use std::collections::HashMap;

#[cfg(test)]
const KEEP_RECENT: u64 = 100_000;

#[derive(Clone, Copy)]
pub(super) struct Plan {
    pub cut: usize,
    pub end: usize,
    pub resume: bool,
}

impl Agent {
    pub(super) fn plan_compaction(&self, due: Option<Due>, tools: &[ToolDef]) -> Option<Plan> {
        let pending = self.pending();
        let end = self.messages.len() - pending;
        let history = &self.messages[..end];
        if end == 0 || (end == 1 && is_compacted(&history[0])) {
            return None;
        }
        let available = self
            .context_limit()
            .saturating_sub(self.base_size(tools) + size::messages(&self.messages[end..]));
        let budget = (self.context_window() / 10).min(available / 2);
        let cut = if due == Some(Due::Window) && budget > 0 {
            // Calibrate local sizes against the measured part only. Newly
            // appended results have not been counted by the provider yet.
            let target = self
                .context
                .and_then(|(len, tokens)| {
                    let measured = tokens.checked_sub(self.base_size(tools))?;
                    if measured <= budget {
                        return None;
                    }
                    let estimate = size::messages(history.get(..len)?);
                    Some(estimate.saturating_mul(budget) / measured)
                })
                .unwrap_or(budget);
            let candidate = prefix_len(history, target);
            // A complete tool group may exceed the target. Keep room for the summary.
            if size::messages(&history[candidate..]) > available / 2 {
                end
            } else {
                candidate
            }
        } else {
            end
        };
        Some(Plan {
            cut,
            end,
            resume: due.is_some() && pending == 0 && cut == end,
        })
    }
}

// A folded result can refer to an earlier output. Do not strand that
// reference or split a parallel tool call from its results.
fn prefix_len(history: &[Message], target: u64) -> usize {
    let mut outputs = HashMap::new();
    for (i, m) in history.iter().enumerate() {
        for b in &m.content {
            if let Some(id) = b["tool_use_id"].as_str() {
                outputs.insert(id, i);
            }
        }
    }
    let mut earliest = history.len();
    let mut kept = 0;
    let mut best = None;
    for i in (2..history.len()).rev() {
        let m = &history[i];
        kept += size::messages(std::slice::from_ref(m));
        for b in &m.content {
            if b["type"] != "tool_result" {
                continue;
            }
            // References can sit beside new text and other images in a mixed result.
            for s in b["content"].as_str().into_iter().chain(
                b["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str()),
            ) {
                if (s.starts_with("[Same ") || s.starts_with("[Lines "))
                    && let Some((_, rest)) = s.split_once("tool result ")
                    && let Some((id, _)) = rest.split_once(" above.")
                    && let Some(&source) = outputs.get(id)
                {
                    earliest = earliest.min(source);
                }
            }
        }
        if i > earliest || has_tool_results(m) {
            continue;
        }
        // Prefer an intact user turn. Inside a long turn keep the complete
        // assistant request and its following result message together.
        if m.role == "assistant" && !has_tool_results(&history[i - 1]) {
            continue;
        }
        let distance = kept.abs_diff(target);
        if best.is_none_or(|(d, _)| distance < d) {
            best = Some((distance, i));
        }
        if kept >= target {
            break;
        }
    }
    best.map_or(history.len(), |(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pair(id: &str, result: &str) -> [Message; 2] {
        let mut call = Message::user(vec![
            json!({"type":"tool_use","id":id,"name":"read","input":{}}),
        ]);
        call.role = "assistant";
        [
            call,
            Message::user(vec![
                json!({"type":"tool_result","tool_use_id":id,"content":result}),
            ]),
        ]
    }

    #[test]
    fn large_turn_retains_complete_pairs_and_their_folded_sources() {
        let mut h = vec![Message::user(vec![])];
        for i in 0..10 {
            h.extend(pair(&i.to_string(), &"a".repeat(200_000)));
        }
        assert_eq!(prefix_len(&h, KEEP_RECENT), 17);
        h.extend(pair(
            "10",
            "[Same output as tool result 6 above. Reuse that text.]",
        ));
        assert_eq!(prefix_len(&h, KEEP_RECENT), 13);
        h.last_mut().unwrap().content[0]["content"] = json!([
            {"type":"text","text":"current validation"},
            {"type":"text","text":"[Same image as tool result 6 above. Reuse attachment 2.]"},
            {"type":"image","source":{"data":"AAAA"}}
        ]);
        assert_eq!(prefix_len(&h, KEEP_RECENT), 13);
    }
}
