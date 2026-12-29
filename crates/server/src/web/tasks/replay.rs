//! Reconcile the saved model conversation with what the user actually saw.
//! A conversation can predate trajectory recording, and either store can be
//! one write ahead after a crash. The observed order wins where they overlap.
use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Transcript {
    rows: Vec<Block>,
}

struct Block {
    event: Value,
    end: Option<Value>,
}

impl Transcript {
    pub fn push(&mut self, event: Value) {
        let Some(kind) = event["type"].as_str() else {
            return;
        };
        match kind {
            "resumed" => {
                self.close_interruption();
                return;
            }
            "rewind" => {
                // Prefer the indexed prompt. Old steering events may have
                // only text; with no safe anchor, use the saved messages.
                let start = self.rows.iter().rposition(|row| {
                    let prompt = &row.event;
                    prompt["type"] == "user"
                        && (prompt["turn"] == event["turn"]
                            || (prompt["turn"].is_null() && prompt["text"] == event["prompt"]))
                });
                self.rows.truncate(start.unwrap_or(0));
                return;
            }
            "reset" => {
                self.rows.clear();
                return;
            }
            "thinking_end" | "text_end" => {
                if let Some(last) = self.rows.last_mut()
                    && last.event["type"] == kind.trim_end_matches("_end")
                {
                    last.end = Some(event);
                }
                return;
            }
            "thinking" | "text" => {
                let Some(delta) = event["text"].as_str().filter(|t| !t.is_empty()) else {
                    return;
                };
                if event["complete"] != true
                    && let Some(last) = self.rows.last_mut()
                    && last.end.is_none()
                    && last.event["type"] == kind
                    && last.event["complete"] != true
                    && let Value::String(text) = &mut last.event["text"]
                {
                    text.push_str(delta);
                    return;
                }
            }
            // Never replay stale approval forms, browser actions, statuses,
            // progress counters or other live-only effects after a restart.
            "user" | "tool_call" | "tool_result" | "hook" | "note" | "compact" | "retry"
            | "artifact.published" | "turn_changes" | "done" | "cancelled" | "error" => {}
            _ => return,
        }
        self.rows.push(Block { event, end: None });
    }

    fn close_interruption(&mut self) {
        if let Some(last) = self.rows.last_mut() {
            match last.event["type"].as_str() {
                Some("cancelled") => last.event = json!({"type":"done"}),
                Some("done" | "error") => {}
                _ => self.push(json!({"type":"done"})),
            }
        }
    }

    pub fn merge(mut self, history: Vec<Value>, interrupted: bool) -> Vec<Value> {
        if self.rows.is_empty() {
            return history;
        }
        let mut saved = Transcript::default();
        for event in history {
            saved.push(event);
        }
        // A shutdown produces a cancelled frame too. The recovery banner
        // already reports that interruption; it was not a user stop.
        if interrupted
            && let Some(last) = self.rows.last_mut()
            && last.event["type"] == "cancelled"
        {
            last.event = json!({"type":"done"});
        }

        // A recording may begin halfway through a conversation. Only match
        // calls, answers and steering within the same numbered prompt. Some
        // providers reuse the same call ids in every request.
        let mut numbered = HashMap::new();
        for (i, row) in self.rows.iter().enumerate() {
            if let Some(n) = row.prompt() {
                numbered.insert(n, i);
            }
        }
        let mut anchors = vec![None; self.rows.len()];
        let mut matches = vec![None; saved.rows.len()];
        for (j, row) in saved.rows.iter().enumerate() {
            if let Some(n) = row.prompt()
                && let Some(&i) = numbered.get(&n)
            {
                let observed = &self.rows[i].event;
                // Commands are displayed as typed, but expanded for the model.
                if observed["text"] == row.event["text"]
                    || observed["text"]
                        .as_str()
                        .is_some_and(|s| s.starts_with('/'))
                {
                    anchors[i] = Some(j);
                    matches[j] = Some(i);
                }
            }
        }

        let mut positions: HashMap<_, VecDeque<usize>> = HashMap::new();
        let joined = self.split_streams();
        let mut scope = None;
        for (i, row) in self.rows.iter().enumerate() {
            scope = anchors[i].or(scope);
            if row.prompt().is_some() {
                continue;
            }
            if let Some((kind, mut id, name)) = key(&row.event) {
                if let Some(text) = joined.get(&i) {
                    id = text.trim();
                }
                positions
                    .entry((scope, kind, id, name))
                    .or_default()
                    .push_back(i);
            }
        }
        let tail_scope = scope;
        scope = None;
        let mut completed_tail = None;
        for (j, row) in saved.rows.iter().enumerate() {
            if matches[j].is_some() {
                scope = Some(j);
                continue;
            }
            let Some((kind, id, name)) = key(&row.event) else {
                continue;
            };
            matches[j] = positions
                .get_mut(&(scope, kind, id, name))
                .and_then(VecDeque::pop_front);
            // A command sent while the model worked shows as typed too.
            if matches[j].is_none() && kind == "user" && row.prompt().is_none() {
                matches[j] = positions
                    .iter_mut()
                    .filter(|((at, kind, typed, _), rows)| {
                        *at == scope
                            && *kind == "user"
                            && typed.starts_with('/')
                            && !rows.is_empty()
                    })
                    .min_by_key(|(_, rows)| rows[0])
                    .and_then(|(_, rows)| rows.pop_front());
            }
            // A crash can leave the last streamed block shorter than the
            // saved message. Restore the missing suffix exactly once.
            if matches[j].is_none()
                && scope == tail_scope
                && completed_tail.is_none()
                && matches!(kind, "text" | "thinking")
                && let Some(last) = self.rows.last()
                && last.end.is_none()
                && last.event["type"] == kind
                && last.event["complete"] != true
                && let Some(prefix) = last.event["text"].as_str()
                && let Some(full) = row.event["text"].as_str()
            {
                let i = self.rows.len() - 1;
                let streamed = joined.get(&i).map_or(prefix, String::as_str);
                if let Some(suffix) = full.strip_prefix(streamed).filter(|s| !s.is_empty()) {
                    completed_tail = Some(format!("{prefix}{suffix}"));
                    matches[j] = Some(i);
                }
            }
        }
        drop(positions);
        if let Some(text) = completed_tail {
            self.rows.last_mut().unwrap().event["text"] = Value::String(text);
        }
        // Only a saved user message may supply a fork position. An earlier
        // failed request can have the same index as the successful retry.
        for row in &mut self.rows {
            if row.event["type"] == "user" {
                row.event.as_object_mut().unwrap().remove("turn");
            }
        }

        // Fill gaps from messages immediately before their next shared
        // anchor. Do not reorder parallel tool results into message order.
        let mut inserts: HashMap<usize, Vec<Block>> = HashMap::new();
        let mut pending = Vec::new();
        for (saved, index) in saved.rows.into_iter().zip(matches) {
            if let Some(i) = index {
                if !pending.is_empty() {
                    inserts.entry(i).or_default().append(&mut pending);
                }
                let observed = &mut self.rows[i];
                if observed.end.is_none() {
                    observed.end = saved.end;
                }
                // Only actual message boundaries may be forked. Steering
                // gets its number once the input has been saved.
                if observed.event["type"] == "user" {
                    observed.event["turn"] = saved.event["turn"].clone();
                    if observed.event["at"].is_null() && saved.event["at"].is_u64() {
                        observed.event["at"] = saved.event["at"].clone();
                    }
                    if observed.event["images"]
                        .as_array()
                        .is_none_or(Vec::is_empty)
                        && saved.event["images"].is_array()
                    {
                        observed.event["images"] = saved.event["images"].clone();
                    }
                }
            } else {
                pending.push(saved);
            }
        }
        // A prompt queued during the last request or a final response may
        // be durable in messages before the corresponding trajectory flush.
        inserts
            .entry(self.rows.len())
            .or_default()
            .append(&mut pending);
        let mut events = Vec::new();
        let mut emit = |mut row: Block| {
            if row.event["type"] == "thinking" && row.end.is_none() {
                // An incomplete historical fragment has no measured duration.
                row.event["complete"] = Value::Bool(true);
            }
            events.push(row.event);
            events.extend(row.end);
        };
        let len = self.rows.len();
        for (i, row) in self.rows.into_iter().enumerate() {
            if let Some(rows) = inserts.remove(&i) {
                rows.into_iter().for_each(&mut emit);
            }
            emit(row);
        }
        if let Some(rows) = inserts.remove(&len) {
            rows.into_iter().for_each(emit);
        }
        events
    }

    // A steering message can split one model block into several visible
    // fragments. Match their combined text without moving the message.
    fn split_streams(&self) -> HashMap<usize, String> {
        let mut joined = HashMap::new();
        let mut previous: Option<usize> = None;
        for (i, row) in self.rows.iter().enumerate() {
            if row.event["type"] == "user" && row.prompt().is_none() {
                continue;
            }
            if let Some(p) = previous
                && self.rows[p].event["type"] == row.event["type"]
            {
                let mut text: String = joined.remove(&p).unwrap_or_else(|| {
                    self.rows[p].event["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                });
                text.push_str(row.event["text"].as_str().unwrap_or_default());
                joined.insert(i, text);
            }
            previous = (matches!(row.event["type"].as_str(), Some("thinking" | "text"))
                && row.end.is_none()
                && row.event["complete"] != true)
                .then_some(i);
        }
        joined
    }
}

impl Block {
    fn prompt(&self) -> Option<u64> {
        if self.event["type"] == "user" {
            self.event["turn"].as_u64()
        } else {
            None
        }
    }
}

/// Only identifiers present in both formats make good anchors. In particular
/// a nested script call never matches a model tool_use block.
fn key(event: &Value) -> Option<(&str, &str, &str)> {
    let kind = event["type"].as_str()?;
    let (id, name) = match kind {
        "tool_call" | "tool_result" if event["parent"].is_null() => (
            event["id"].as_str().unwrap_or_default(),
            event["name"].as_str()?,
        ),
        "user" | "text" | "thinking" | "note" => (event["text"].as_str()?.trim(), ""),
        "artifact.published" => (event["artifact"]["id"].as_str()?, ""),
        "turn_changes" => (event["turn"].as_str()?, ""),
        "compact" => ("", ""),
        _ => return None,
    };
    Some((kind, id, name))
}
