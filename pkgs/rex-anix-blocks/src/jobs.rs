//! One shared, serialized worker for the whole plugin process.
//!
//! Every block posts work here and polls results from `wake`. Only the rex-block
//! event loop writes protocol frames; worker threads never touch `Cx` or stdout.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use rex_block::Cx;
use serde_json::Value;

use crate::log;

pub const POLL: Duration = Duration::from_millis(50);

pub struct JobResult {
    pub tag: &'static str,
    pub seq: u64,
    pub result: Result<Value, String>,
}

#[derive(Default)]
struct State {
    live: HashSet<String>,
    results: HashMap<String, Vec<JobResult>>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

type Work = Box<dyn FnOnce() + Send + 'static>;

fn sender() -> Option<Sender<Work>> {
    static SENDER: OnceLock<Option<Sender<Work>>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let (send, receive) = channel::<Work>();
            match thread::Builder::new()
                .name("rex-anix-worker".into())
                .spawn(move || {
                    while let Ok(job) = receive.recv() {
                        let _ = catch_unwind(AssertUnwindSafe(job));
                    }
                }) {
                Ok(_) => Some(send),
                Err(e) => {
                    log::line(&format!("cannot start the worker thread: {e}"));
                    None
                }
            }
        })
        .clone()
}

pub fn register(block_id: &str) {
    let mut state = state();
    state.live.insert(block_id.to_owned());
    state.results.remove(block_id);
}

pub fn unregister(block_id: &str) {
    let mut state = state();
    state.live.remove(block_id);
    state.results.remove(block_id);
}

pub fn take_results(block_id: &str) -> Vec<JobResult> {
    state().results.remove(block_id).unwrap_or_default()
}

pub fn enqueue<F>(block_id: &str, tag: &'static str, seq: u64, work: F) -> bool
where
    F: FnOnce() -> Result<Value, String> + Send + 'static,
{
    let Some(sender) = sender() else {
        return false;
    };
    let block = block_id.to_owned();
    let job = move || {
        let outcome = match catch_unwind(AssertUnwindSafe(work)) {
            Ok(result) => result,
            Err(panic) => Err(format!("the job panicked: {}", panic_message(&*panic))),
        };
        let mut state = state();
        if !state.live.contains(&block) {
            return;
        }
        state.results.entry(block).or_default().push(JobResult {
            tag,
            seq,
            result: outcome,
        });
    };
    sender.send(Box::new(job)).is_ok()
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

/// Per-block bookkeeping for work in flight.
#[derive(Default)]
pub struct Jobs {
    pending: usize,
    next_seq: u64,
}

impl Jobs {
    pub fn start<F>(&mut self, cx: &mut Cx<'_>, tag: &'static str, work: F) -> Option<u64>
    where
        F: FnOnce() -> Result<Value, String> + Send + 'static,
    {
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        if enqueue(cx.id(), tag, seq, work) {
            self.pending += 1;
            cx.wake_in(POLL);
            Some(seq)
        } else {
            log::line("the worker is not running");
            None
        }
    }

    pub fn finish(&mut self) {
        self.pending = self.pending.saturating_sub(1);
    }

    pub fn reschedule(&self, cx: &mut Cx<'_>) {
        if self.pending > 0 {
            cx.wake_in(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::*;

    fn wait_for(block_id: &str, wanted: usize) -> Vec<JobResult> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut results = Vec::new();
        loop {
            // take_results drains the queue; keep earlier arrivals instead of
            // dropping them when the next result lands on a later poll.
            results.extend(take_results(block_id));
            if results.len() >= wanted || Instant::now() >= deadline {
                return results;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn drops_results_for_unknown_blocks_and_survives_panics() {
        let id = format!("block:jobs-test-{}", std::process::id());
        register(&id);
        assert!(enqueue(&id, "panic", 1, || panic!("on purpose")));
        assert!(enqueue(&id, "ok", 2, || Ok(json!({"ok": true}))));
        let results = wait_for(&id, 2);
        assert_eq!(results.len(), 2);
        assert!(
            results
                .iter()
                .any(|r| r.tag == "panic" && r.result.is_err())
        );
        assert!(
            results
                .iter()
                .any(|r| r.tag == "ok" && r.result.as_ref().is_ok_and(|v| v["ok"] == true))
        );
        unregister(&id);
        assert!(enqueue(&id, "late", 3, || Ok(json!({"late": true}))));
        thread::sleep(Duration::from_millis(80));
        assert!(take_results(&id).is_empty());
    }
}
