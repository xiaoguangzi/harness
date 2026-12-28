//! The runtime drives admission and shutdown. QuickJS stays on its own
//! thread and owns the CPU budget (which excludes waits for tool replies).
use futures::{StreamExt, stream::FuturesUnordered};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::Sender,
};
use std::time::Duration;
use tokio::sync::{mpsc::Receiver, oneshot};
use tokio::time::{Instant, sleep_until};

use super::executor::SCRIPT_LIMIT;

pub(crate) const SCRIPT_BACKLOG: usize = SCRIPT_LIMIT * 2;
const STOP_GRACE: Duration = Duration::from_millis(500);

struct Shutdown(Arc<AtomicBool>);

impl Drop for Shutdown {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Keep exactly one admission loop for both awaited and fire-and-forget
/// calls. On ordinary script return, still drain the channel at the same
/// concurrency. A stop revokes unstarted work but never drops admitted writes.
pub(crate) async fn execute_script<C, R, E, F: Future>(
    mut calls: Receiver<C>,
    replies: Sender<R>,
    mut done: oneshot::Receiver<E>,
    stop: Arc<AtomicBool>,
    mut submit: impl FnMut(C) -> F,
    mut collect: impl FnMut(F::Output, bool) -> (Option<R>, bool),
) -> (Option<E>, Option<&'static str>) {
    let _shutdown = Shutdown(stop.clone());
    let mut replies = Some(replies);
    let mut running = FuturesUnordered::new();
    let mut accepting = true;
    let mut thread = true;
    let mut result = None;
    let mut reason = None;
    let mut deadline = None;
    while thread || accepting || !running.is_empty() {
        let interrupt = tokio::select! {
            biased;
            _ = super::cancelled(), if reason.is_none() => {
                super::skipped();
                Some("the user cancelled this script")
            }
            _ = super::steering(), if reason.is_none() => Some("a new instruction arrived"),
            ended = &mut done, if thread => {
                thread = false;
                result = ended.ok();
                calls.close();
                replies = None;
                continue;
            }
            _ = async { if let Some(at) = deadline { sleep_until(at).await } }, if thread && deadline.is_some() => {
                thread = false;
                continue;
            }
            returned = running.next(), if !running.is_empty() => {
                let (reply, halted) = collect(returned.expect("not empty"), replies.is_some());
                if let (Some(tx), Some(reply)) = (&replies, reply) { let _ = tx.send(reply); }
                (halted && reason.is_none()).then_some("a hook stopped the turn")
            }
            next = calls.recv(), if accepting && running.len() < SCRIPT_LIMIT => {
                match next {
                    Some(call) => running.push(submit(call)),
                    None => accepting = false,
                }
                continue;
            }
        };
        if let Some(why) = interrupt {
            reason = Some(why);
            accepting = false;
            calls.close();
            stop.store(true, Ordering::Relaxed);
            replies = None;
            deadline = Some(Instant::now() + STOP_GRACE);
        }
    }
    (result, reason)
}
