//! Messages that arrive while the agent works: how the model is shown them,
//! how soon, and that it answers them.
//!
//! Bare text after a page of tool results reads like one more of them. Of
//! 18 such messages in recorded sessions, 3 were answered by the next
//! response; after others the model worked on for over 50 steps without a
//! word. So a message is announced, is the last thing the model reads, and
//! is brought up again until there is a reply. Nor does it wait for
//! reasoning or a command that takes minutes.

use std::time::Duration;

use serde_json::{Value, json};

use super::inbox::{Arrived, Inbox};
use crate::llm::Message;

/// How the announcement of a message starts.
pub(super) const START: &str = "<message-while-working>";
const FROM_USER: &str = "<message-while-working>\nThe user sent what follows while you were working and is waiting \
for a reaction. It takes precedence over your current plan.\n\
- Begin your next response with a short reply in plain text, in the user's language, before any tool call. Answer a \
question directly; if it is about progress, say what is done, what you are on and what is left.\n\
- If it corrects, narrows or stops the work, act on that from this step on. If it adds work, say when you will do it. \
If it asks why you are slow or have not begun, take the hint: stop exploring and do the next real step.\n\
- Then go on with the task, unless the message ends it.\n</message-while-working>";
const FROM_AGENT: &str = "<message-while-working>\nThe agent that started you sent what follows while you were \
working. It changes or adds to your task and takes precedence over your current plan: act on it from this step on.\n\
</message-while-working>";

/// How often the model is told that it has not replied.
const REMINDERS: u8 = 2;
/// How much of a message a reminder quotes.
const QUOTED: usize = 300;

/// How long a response that is still only reasoning may go on once a
/// message waits, before it is given up for a request with the message.
/// Most responses get to their point sooner.
const REASONING_GRACE: Duration = Duration::from_secs(10);
/// How long a command may go on in the foreground once a message waits.
const COMMAND_GRACE: Duration = Duration::from_secs(5);

/// Resolves when a message has waited long enough for a response that is
/// still only reasoning.
pub(super) async fn outwaits_reasoning(inbox: &Inbox) {
    outwaits(inbox, REASONING_GRACE).await;
}

/// Resolves when a message has waited long enough for a command.
pub(crate) async fn outwaits_command(inbox: &Inbox) {
    outwaits(inbox, COMMAND_GRACE).await;
}

async fn outwaits(inbox: &Inbox, grace: Duration) {
    loop {
        inbox.message_waits().await;
        tokio::time::sleep(grace).await;
        // It may have been taken back.
        if inbox.has_message() {
            return;
        }
    }
}

/// Adds what arrived to the history. In the middle of the work, after tool
/// results, messages are announced; after a finished reply they are simply
/// the next prompt. `unanswered` then expects a reply; a subagent, which
/// speaks to nobody while it works, has none.
pub(super) fn deliver(
    history: &mut Vec<Message>,
    arrived: Arrived,
    unanswered: Option<&mut Unanswered>,
) {
    if history.last().is_none_or(|m| m.role != "user") {
        history.push(Message::user(Vec::new()));
    }
    let last = history.last_mut().unwrap();
    let working = last.content.iter().any(|b| b["type"] == "tool_result");
    if working && !arrived.messages.is_empty() {
        // The hints on how to go on with the work would compete with it.
        last.content.retain(|b| !is_hint(b));
    }
    last.content.extend(arrived.notes);
    if !working {
        // Each is a prompt of its own, also beside one not answered yet.
        if last.content.is_empty() {
            history.pop();
        }
        history.extend(arrived.messages.into_iter().map(Message::user));
        return;
    }
    if arrived.messages.is_empty() {
        return;
    }
    let announcement = match unanswered {
        Some(unanswered) => {
            unanswered.expect(&arrived.messages);
            FROM_USER
        }
        None => FROM_AGENT,
    };
    last.content
        .push(json!({"type": "text", "text": announcement}));
    last.content.extend(arrived.messages.into_iter().flatten());
}

fn is_hint(block: &Value) -> bool {
    block["text"]
        .as_str()
        .is_some_and(|t| t.starts_with("<harness-progress>"))
}

/// The messages announced in the middle of a turn that `message`, one with
/// tool results, carries: a text for each.
pub fn sent_while_working(message: &Message) -> Vec<&str> {
    let texts = message.content.iter().filter_map(|b| b["text"].as_str());
    texts
        .skip_while(|t| !t.starts_with(START))
        .filter(|t| !t.starts_with('<') && *t != super::INTERRUPTED)
        .collect()
}

/// A message of the user the model has not replied to yet.
#[derive(Default)]
pub(super) struct Unanswered {
    text: Option<String>,
    reminded: u8,
}

impl Unanswered {
    fn expect(&mut self, messages: &[Vec<Value>]) {
        let texts: Vec<&str> = messages
            .iter()
            .filter_map(|blocks| {
                let mut texts = blocks.iter().rev().filter_map(|b| b["text"].as_str());
                texts.find(|t| !t.starts_with('<'))
            })
            .collect();
        if !texts.is_empty() {
            self.text = Some(crate::util::ellipsize(&texts.join("\n"), QUOTED));
            self.reminded = 0;
        }
    }

    /// Any words to the user count as a reply to `response`'s message.
    pub fn check(&mut self, response: &[Value]) {
        let said = |b: &Value| {
            b["type"] == "text" && b["text"].as_str().is_some_and(|t| !t.trim().is_empty())
        };
        if response.iter().any(said) {
            self.text = None;
        }
    }

    /// What to tell the model with the next tool results, if it worked on
    /// without a reply.
    pub fn reminder(&mut self) -> Option<String> {
        let text = self.text.as_ref().filter(|_| self.reminded < REMINDERS)?;
        self.reminded += 1;
        Some(format!(
            "You have not replied to the message the user sent while you were working: \"{text}\" Begin your next \
             response with a reply in plain text, before any tool call, and make sure your work follows it."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Value {
        json!({"type": "text", "text": text})
    }

    fn arrived(notes: &[&str], messages: &[&str]) -> Arrived {
        Arrived {
            notes: notes.iter().map(|t| text(t)).collect(),
            messages: messages.iter().map(|t| vec![text(t)]).collect(),
            ids: (0..messages.len() as u64).collect(),
        }
    }

    fn texts(message: &Message) -> Vec<&str> {
        message
            .content
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect()
    }

    fn results() -> Message {
        Message::user(vec![
            json!({"type": "tool_result", "tool_use_id": "a", "content": "ok"}),
            text("<harness-progress>Synthesize now.</harness-progress>"),
        ])
    }

    #[test]
    fn a_message_during_work_is_announced_last_and_replaces_the_hints() {
        let mut unanswered = Unanswered::default();
        let mut history = vec![results()];
        deliver(
            &mut history,
            arrived(&["<shell-notification>"], &["停一下", "先回答我"]),
            Some(&mut unanswered),
        );
        assert!(unanswered.reminder().is_some());
        assert_eq!(history.len(), 1);
        assert_eq!(
            texts(&history[0]),
            ["<shell-notification>", FROM_USER, "停一下", "先回答我"]
        );
        assert_eq!(sent_while_working(&history[0]), ["停一下", "先回答我"]);
    }

    #[test]
    fn notes_alone_keep_the_hints_and_a_message_after_a_reply_is_a_prompt() {
        let mut history = vec![results()];
        deliver(
            &mut history,
            arrived(&["note"], &[]),
            Some(&mut Unanswered::default()),
        );
        assert_eq!(texts(&history[0]).len(), 2);
        assert!(sent_while_working(&history[0]).is_empty());

        history.push(Message {
            role: "assistant",
            content: vec![text("done")],
            source: None,
            at: None,
        });
        let mut unanswered = Unanswered::default();
        deliver(&mut history, arrived(&[], &["next"]), Some(&mut unanswered));
        assert!(unanswered.reminder().is_none());
        deliver(
            &mut history,
            arrived(&["note"], &["another"]),
            Some(&mut unanswered),
        );
        assert_eq!(texts(&history[2]), ["next", "note"]);
        assert_eq!(texts(&history[3]), ["another"]);
    }

    #[test]
    fn the_model_is_reminded_until_it_says_something() {
        let mut unanswered = Unanswered::default();
        assert!(unanswered.reminder().is_none());
        let call = json!({"type": "tool_use", "id": "a", "name": "bash", "input": {}});
        unanswered.expect(&[vec![text("怎么还没好")]]);
        unanswered.check(&[call.clone(), text(" ")]);
        assert!(unanswered.reminder().unwrap().contains("怎么还没好"));
        assert!(unanswered.reminder().is_some());
        assert!(unanswered.reminder().is_none(), "it gives up in the end");
        unanswered.expect(&[vec![text("好了吗")]]);
        unanswered.check(&[text("快了"), call]);
        assert!(unanswered.reminder().is_none());
    }

    #[tokio::test]
    async fn a_message_taken_back_interrupts_nothing() {
        let (inbox, grace) = (Inbox::default(), Duration::from_millis(10));
        let id = inbox.push_message(vec![text("a")], None);
        let wait = tokio::time::timeout(Duration::from_millis(100), outwaits(&inbox, grace));
        let (waited, ()) = tokio::join!(wait, async { assert!(inbox.withdraw(id)) });
        assert!(waited.is_err());
        inbox.push_message(vec![text("b")], None);
        outwaits(&inbox, grace).await;
    }
}
