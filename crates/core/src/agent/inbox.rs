//! The agent's inbox: what arrives for the model from outside its turn.

use std::sync::{Arc, Mutex};

use crate::runtime::Delivery;
use serde_json::{Value, json};
use tokio::sync::Notify;

/// What arrives for the model while it works or waits: messages from
/// whoever it works for, reports of background work, and notes. The loop
/// hands over what has arrived with its next request; a frontend starts a
/// turn for it when the agent is idle.
#[derive(Default)]
pub struct Inbox {
    queue: Mutex<Queue>,
    arrived: Notify,
    /// Called after each push that wants a turn.
    on_wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

#[derive(Default)]
struct Queue {
    entries: Vec<Entry>,
    next_id: u64,
    received: Vec<i64>,
}

enum Kind {
    /// What the harness has to say, such as a hook's feedback.
    Note,
    /// The result of the work this key names.
    Report(String),
    /// From whoever the agent works for: the user, or for a subagent the
    /// agent that started it.
    Message(Delivery),
}

struct Entry {
    id: u64,
    kind: Kind,
    blocks: Vec<Value>,
    /// Whether it should start a turn of its own, rather than wait for the
    /// next one.
    wake: bool,
    receipt: Option<i64>,
}

impl Entry {
    fn reports(&self, key: &str) -> bool {
        matches!(&self.kind, Kind::Report(k) if k == key)
    }

    fn is_message(&self) -> bool {
        matches!(self.kind, Kind::Message(_))
    }
}

/// What the loop took out of the inbox. Messages are kept apart: they come
/// last, where the model heeds them most.
#[derive(Default)]
pub struct Arrived {
    /// Notes and reports.
    pub notes: Vec<Value>,
    pub messages: Vec<Vec<Value>>,
    /// The ids [`Inbox::push_message`] gave the messages.
    pub ids: Vec<u64>,
}

impl Arrived {
    pub fn is_empty(&self) -> bool {
        self.notes.is_empty() && self.messages.is_empty()
    }

    pub fn append(&mut self, later: Arrived) {
        self.notes.extend(later.notes);
        self.messages.extend(later.messages);
        self.ids.extend(later.ids);
    }

    pub fn into_blocks(self) -> Vec<Value> {
        let messages = self.messages.into_iter().flatten();
        self.notes.into_iter().chain(messages).collect()
    }
}

impl Inbox {
    /// Queues a note for the model. With `wake`, an idle agent should run a
    /// turn for it; otherwise it goes along with the next one.
    pub fn push(&self, text: String, wake: bool) {
        self.push_blocks(vec![json!({"type": "text", "text": text})], wake);
    }

    /// Queues content blocks as a note, like [`Inbox::push`].
    pub fn push_blocks(&self, blocks: Vec<Value>, wake: bool) {
        self.enqueue(Kind::Note, blocks, wake, None);
    }

    /// Queues a message from whoever the agent works for; returns an id to
    /// follow it by. `receipt` names its saved copy, which is needed until
    /// the conversation is saved with the message in it.
    pub fn push_message(&self, blocks: Vec<Value>, receipt: Option<i64>) -> u64 {
        self.send_message(blocks, receipt, Delivery::Steer)
    }

    pub fn send_message(&self, blocks: Vec<Value>, receipt: Option<i64>, mode: Delivery) -> u64 {
        self.enqueue(Kind::Message(mode), blocks, true, receipt)
    }

    pub fn push_completion(&self, key: String, text: String) {
        self.push_report(key, text, true);
    }

    /// Queues the result of the work `key` names; with `wake` it starts a
    /// turn when the agent is idle. Whoever collects the result before the
    /// loop does takes it out again ([`Inbox::acknowledge`]), so the model
    /// gets it once.
    pub fn push_report(&self, key: String, text: String, wake: bool) {
        self.enqueue(
            Kind::Report(key),
            vec![json!({"type": "text", "text": text})],
            wake,
            None,
        );
    }

    /// Queues a result like [`Inbox::push_completion`]; `receipt` names its
    /// saved copy, as for a message.
    pub fn push_saved_report(&self, key: String, blocks: Vec<Value>, receipt: Option<i64>) {
        self.enqueue(Kind::Report(key), blocks, true, receipt);
    }

    /// The receipts of what was taken out since the last call.
    pub fn take_receipts(&self) -> Vec<i64> {
        std::mem::take(&mut self.queue.lock().unwrap().received)
    }

    /// Explicitly collected results must not also wake a later turn. False
    /// if the result was not waiting any more.
    pub fn acknowledge(&self, key: &str) -> bool {
        let mut queue = self.queue.lock().unwrap();
        let before = queue.entries.len();
        queue.entries.retain(|e| !e.reports(key));
        queue.entries.len() < before
    }

    /// Whether the result of `key` still waits.
    pub fn holds(&self, key: &str) -> bool {
        self.any(|e| e.reports(key))
    }

    /// Resolves once something other than a report wants the model's
    /// attention, which ends a wait for reports.
    pub async fn input_wanted(&self) {
        self.until(|e| {
            e.wake && !matches!(e.kind, Kind::Report(_) | Kind::Message(Delivery::Queue))
        })
        .await;
    }

    /// Only steering messages request an early boundary. Queued input
    /// still wakes idle conversations and is delivered in arrival order.
    pub(crate) async fn steering(&self) -> u64 {
        self.until(|e| matches!(e.kind, Kind::Message(Delivery::Steer)))
            .await
    }

    pub(crate) async fn removed(&self, id: u64) {
        loop {
            let changed = self.arrived.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self.waiting(id) {
                return;
            }
            changed.await;
        }
    }

    #[cfg(test)]
    pub fn has_message(&self) -> bool {
        self.any(Entry::is_message)
    }

    /// Resolves once something waiting wants a turn.
    pub async fn wanted(&self) {
        self.until(|e| e.wake).await;
    }

    /// Whether something waiting wants a turn.
    pub fn wants_turn(&self) -> bool {
        self.any(|e| e.wake)
    }

    /// Whether the message `id` still waits, not yet taken.
    pub fn waiting(&self, id: u64) -> bool {
        self.any(|e| e.id == id)
    }

    fn any(&self, wanted: impl Fn(&Entry) -> bool) -> bool {
        self.queue.lock().unwrap().entries.iter().any(wanted)
    }

    async fn until(&self, wanted: impl Fn(&Entry) -> bool) -> u64 {
        loop {
            let arrived = self.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            if let Some(entry) = self
                .queue
                .lock()
                .unwrap()
                .entries
                .iter()
                .find(|e| wanted(e))
            {
                return entry.id;
            }
            arrived.await;
        }
    }

    fn enqueue(&self, kind: Kind, blocks: Vec<Value>, wake: bool, receipt: Option<i64>) -> u64 {
        // Reports and messages are published under a task's state lock,
        // which a frontend's hook takes too.
        let deferred = !matches!(kind, Kind::Note);
        let id = {
            let mut guard = self.queue.lock().unwrap();
            let queue = &mut *guard;
            let earlier = match &kind {
                Kind::Report(key) => queue.entries.iter_mut().find(|e| e.reports(key)),
                _ => None,
            };
            if let Some(earlier) = earlier {
                // A newer report on the same work replaces one still
                // waiting, so repeated finish or cancel reports do not queue
                // duplicates. The saved copy of the old one goes too.
                earlier.blocks = blocks;
                earlier.wake = wake;
                if receipt.is_some() {
                    queue
                        .received
                        .extend(std::mem::replace(&mut earlier.receipt, receipt));
                }
                earlier.id
            } else {
                let id = queue.next_id;
                queue.next_id += 1;
                queue.entries.push(Entry {
                    id,
                    kind,
                    blocks,
                    wake,
                    receipt,
                });
                id
            }
        };
        if wake {
            self.arrived.notify_waiters();
            let hook = self.on_wake.lock().unwrap().clone();
            match hook {
                Some(hook) if deferred => {
                    tokio::spawn(async move { hook() });
                }
                Some(hook) => hook(),
                None => {}
            }
        }
        id
    }

    /// Takes back the message `id`, if it still waits.
    pub fn withdraw(&self, id: u64) -> bool {
        !self.take_where(|e| e.id == id).is_empty()
    }

    pub fn clear(&self) {
        self.take();
    }

    /// Takes everything waiting.
    pub fn take(&self) -> Arrived {
        self.take_where(|_| true)
    }

    /// Takes only the messages, leaving reports and notes for the next turn.
    pub fn take_messages(&self) -> Arrived {
        self.take_where(Entry::is_message)
    }

    fn take_where(&self, wanted: impl Fn(&Entry) -> bool) -> Arrived {
        let mut queue = self.queue.lock().unwrap();
        let mut taken = Arrived::default();
        for entry in std::mem::take(&mut queue.entries) {
            if !wanted(&entry) {
                queue.entries.push(entry);
                continue;
            }
            queue.received.extend(entry.receipt);
            if entry.is_message() {
                taken.ids.push(entry.id);
                taken.messages.push(entry.blocks);
            } else {
                taken.notes.extend(entry.blocks);
            }
        }
        drop(queue);
        if !taken.ids.is_empty() {
            self.arrived.notify_waiters();
        }
        taken
    }

    /// Sets what to call when something arrives that wants a turn, such
    /// as starting one in a frontend.
    pub fn on_wake(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.on_wake.lock().unwrap() = Some(Arc::new(hook));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Vec<Value> {
        vec![json!({"type": "text", "text": text})]
    }

    #[test]
    fn a_newer_report_replaces_the_waiting_one_and_both_receipts_are_returned() {
        let inbox = Inbox::default();
        inbox.push_saved_report("session:s1".into(), text("first"), Some(10));
        inbox.push_saved_report("session:s1".into(), text("second"), Some(11));
        assert!(inbox.wants_turn());
        let blocks = inbox.take().into_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["text"], "second");
        assert_eq!(inbox.take_receipts(), vec![10, 11]);
        assert!(inbox.take_receipts().is_empty());
    }

    #[test]
    fn acknowledge_removes_only_the_named_report() {
        let inbox = Inbox::default();
        inbox.push_completion("session:s1".into(), "s1".into());
        inbox.push_completion("session:s2".into(), "s2".into());
        assert!(inbox.acknowledge("session:s1"));
        assert!(!inbox.acknowledge("session:s1"));
        let blocks = inbox.take().into_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["text"], "s2");
    }

    #[test]
    fn messages_come_after_everything_else_and_can_be_taken_back() {
        let inbox = Inbox::default();
        let first = inbox.push_message(text("first"), Some(1));
        inbox.push("note".into(), false);
        let second = inbox.push_message(text("second"), Some(2));
        inbox.push_completion("shell_1".into(), "report".into());
        assert!(inbox.withdraw(first));
        assert!(!inbox.withdraw(first));
        assert_eq!(inbox.take_receipts(), vec![1]);
        let arrived = inbox.take();
        assert_eq!(arrived.ids, vec![second]);
        let blocks = arrived.into_blocks();
        let texts: Vec<_> = blocks.iter().map(|b| b["text"].as_str().unwrap()).collect();
        assert_eq!(texts, ["note", "report", "second"]);
        assert!(!inbox.has_message());
    }
}
