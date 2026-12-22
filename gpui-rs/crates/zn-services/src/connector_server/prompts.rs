//! Questions only the person at the computer may answer: whether a program may use the library
//! (`POST /api/auth/pair`) and whether a file that can run code may be opened.
//!
//! The desktop app polls the open question and shows it in its window. The headless engine has no
//! window, so it opens one for the question. That window proves with a key, which it alone gets
//! from the engine, that it is the one asking: without this a program could answer its own
//! question over HTTP.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{PendingClientPairing, PendingProgramOpen};
use crate::api_routes::integration::{DialogWindow, now_ms};

/// How long a question waits for its answer.
const ANSWER_MS: i64 = 60_000;
/// A window that polled this recently is there to show a question.
const UI_POLL_TTL_MS: i64 = 60_000;
/// After a question that was not approved, the engine opens no window for this long. Doubles each
/// time, so that a program that keeps asking cannot keep opening windows.
const COOL_DOWN_MS: i64 = 60_000;
const MAX_COOL_DOWN_MS: i64 = 60 * 60_000;
/// How often a waiting question checks on its window.
const CHECK_EVERY: Duration = Duration::from_millis(250);

/// A question waiting for the person's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PendingPrompt {
    ProgramOpen(PendingProgramOpen),
    ClientPairing(PendingClientPairing),
}

impl PendingPrompt {
    pub fn id(&self) -> &str {
        match self {
            Self::ProgramOpen(prompt) => &prompt.id,
            Self::ClientPairing(prompt) => &prompt.id,
        }
    }
}

/// Opens the engine's question window, which gets this key to ask and answer with.
pub type PromptWake = Box<dyn Fn(&str) -> anyhow::Result<()> + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptOutcome {
    Approved,
    Denied,
    TimedOut,
    NoUiAttached,
    /// Another question is open.
    Busy,
    /// The engine asked recently and was not approved.
    CoolingDown,
}

#[derive(Default)]
struct Queue {
    last_poll: i64,
    /// The one open question.
    active: Option<PendingPrompt>,
    /// The answer to it.
    answer: Option<bool>,
    next_id: u64,
    /// Set in the headless engine.
    window: Option<EngineWindow>,
}

struct EngineWindow {
    window: DialogWindow,
    key: String,
    /// Questions in a row that were not approved.
    refusals: u32,
    closed_until: i64,
}

#[derive(Default)]
pub(super) struct PromptGate {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl PromptGate {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets the headless engine ask, in a window that `wake` opens.
    pub(super) fn open_windows_with(&self, wake: PromptWake) -> anyhow::Result<()> {
        let key = crate::local_auth::generate_token()?;
        let window_key = key.clone();
        self.lock().window = Some(EngineWindow {
            window: DialogWindow::new(Box::new(move || wake(&window_key))),
            key,
            refusals: 0,
            closed_until: 0,
        });
        Ok(())
    }

    /// The open question, for the app's own window.
    pub(super) fn poll(&self) -> Option<PendingPrompt> {
        let mut queue = self.lock();
        queue.last_poll = now_ms();
        queue.active.clone()
    }

    /// Answers the open question. `false` if it is no longer `id`.
    pub(super) fn resolve(&self, id: &str, approved: bool) -> bool {
        let mut queue = self.lock();
        if queue.answer.is_some() || queue.active.as_ref().is_none_or(|open| open.id() != id) {
            return false;
        }
        queue.answer = Some(approved);
        self.changed.notify_all();
        true
    }

    /// Whether `key` is the one the engine gave its question window.
    pub(super) fn is_window_key(&self, key: &str) -> bool {
        self.lock()
            .window
            .as_ref()
            .is_some_and(|window| crate::local_auth::verify_token(&window.key, key))
    }

    /// Ends the open question without an approval, when its server is about to go.
    pub(super) fn cancel(&self) {
        let mut queue = self.lock();
        if queue.active.is_some() && queue.answer.is_none() {
            queue.answer = Some(false);
            self.changed.notify_all();
        }
    }

    /// Asks the question `build` makes from an id, and waits for the answer.
    pub(super) fn ask(&self, build: impl FnOnce(String) -> PendingPrompt) -> PromptOutcome {
        let created = now_ms();
        let mut queue = self.lock();
        if queue.active.is_some() {
            return PromptOutcome::Busy;
        }
        match &queue.window {
            Some(window) if created < window.closed_until => return PromptOutcome::CoolingDown,
            None if created - queue.last_poll > UI_POLL_TTL_MS => {
                return PromptOutcome::NoUiAttached;
            }
            _ => {}
        }
        queue.next_id += 1;
        let id = format!("prompt-{}", queue.next_id);
        queue.active = Some(build(id.clone()));

        let outcome = loop {
            let now = now_ms();
            if let Some(approved) = queue.answer {
                break if approved {
                    PromptOutcome::Approved
                } else {
                    PromptOutcome::Denied
                };
            }
            if now - created >= ANSWER_MS {
                break PromptOutcome::TimedOut;
            }
            let polled = queue.last_poll;
            if let Some(window) = &mut queue.window
                && !window.window.ensure(&id, created, polled, now)
            {
                break PromptOutcome::NoUiAttached;
            }
            queue = self
                .changed
                .wait_timeout(queue, CHECK_EVERY)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        queue.active = None;
        queue.answer = None;
        if let Some(window) = &mut queue.window {
            if outcome == PromptOutcome::Approved {
                window.refusals = 0;
            } else {
                let wait = COOL_DOWN_MS << window.refusals.min(10);
                window.closed_until = now_ms() + wait.min(MAX_COOL_DOWN_MS);
                window.refusals += 1;
            }
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;

    fn pairing(id: String) -> PendingPrompt {
        PendingPrompt::ClientPairing(PendingClientPairing {
            id,
            client_name: "Test".to_owned(),
            origin: None,
        })
    }

    /// An engine's gate, and how often it opened a window.
    fn engine() -> (Arc<PromptGate>, Arc<AtomicUsize>) {
        let gate = Arc::new(PromptGate::default());
        let opened = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&opened);
        gate.open_windows_with(Box::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }))
        .expect("key");
        (gate, opened)
    }

    /// The `nth` window the engine opens: takes the question and answers it.
    fn answer(
        gate: &Arc<PromptGate>,
        (opened, nth): (&Arc<AtomicUsize>, usize),
        approved: bool,
    ) -> std::thread::JoinHandle<()> {
        let gate = Arc::clone(gate);
        let opened = Arc::clone(opened);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                let asked =
                    opened.load(Ordering::SeqCst) == nth && gate.lock().active.is_some();
                if asked && let Some(prompt) = gate.poll() {
                    assert!(gate.resolve(prompt.id(), approved));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no question came");
        })
    }

    #[test]
    fn only_an_answer_approves_and_each_question_opens_one_window() {
        let (gate, opened) = engine();
        for n in 1..=2 {
            let window = answer(&gate, (&opened, n), true);
            assert_eq!(gate.ask(pairing), PromptOutcome::Approved);
            window.join().expect("window");
            assert_eq!(opened.load(Ordering::SeqCst), n);
        }
        assert!(gate.poll().is_none(), "the answered question is gone");
        assert!(!gate.resolve("prompt-1", true), "a late answer changes nothing");
    }

    #[test]
    fn after_a_refusal_no_window_opens_for_a_while_and_longer_each_time() {
        let (gate, opened) = engine();
        let mut waits = Vec::new();
        for n in 1..=3 {
            let window = answer(&gate, (&opened, n), false);
            assert_eq!(gate.ask(pairing), PromptOutcome::Denied);
            window.join().expect("window");
            for _ in 0..20 {
                assert_eq!(gate.ask(pairing), PromptOutcome::CoolingDown);
            }
            assert_eq!(opened.load(Ordering::SeqCst), n);
            let mut queue = gate.lock();
            let engine = queue.window.as_mut().expect("engine");
            waits.push((engine.closed_until - now_ms() + 30_000) / 60_000);
            engine.closed_until = 0; // the time passes
        }
        assert_eq!(waits, [1, 2, 4], "minutes");

        let window = answer(&gate, (&opened, 4), true);
        assert_eq!(gate.ask(pairing), PromptOutcome::Approved);
        window.join().expect("window");
        let window = answer(&gate, (&opened, 5), true);
        assert_eq!(gate.ask(pairing), PromptOutcome::Approved, "no wait after a yes");
        window.join().expect("window");
    }

    #[test]
    fn a_window_that_never_comes_or_cannot_open_refuses_and_starts_the_wait() {
        let (gate, opened) = engine();
        {
            let mut queue = gate.lock();
            let engine = queue.window.as_mut().expect("engine");
            let wake = Arc::clone(&opened);
            engine.window = DialogWindow::new(Box::new(move || {
                wake.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }))
            .attach_within(100);
        }
        assert_eq!(gate.ask(pairing), PromptOutcome::NoUiAttached);
        assert_eq!(gate.ask(pairing), PromptOutcome::CoolingDown);
        assert_eq!(opened.load(Ordering::SeqCst), 1);

        let gate = PromptGate::default();
        gate.open_windows_with(Box::new(|_| Err(anyhow::anyhow!("no display"))))
            .expect("key");
        assert_eq!(gate.ask(pairing), PromptOutcome::NoUiAttached);
        assert_eq!(gate.ask(pairing), PromptOutcome::CoolingDown);
    }

    #[test]
    fn a_second_question_is_turned_away_while_one_is_open() {
        let (gate, opened) = engine();
        let first = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || gate.ask(pairing))
        };
        while gate.lock().active.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let program = |id| {
            PendingPrompt::ProgramOpen(PendingProgramOpen {
                id,
                attachment_key: "AAAA1111".to_owned(),
                title: "setup.sh".to_owned(),
                path: "/tmp/setup.sh".to_owned(),
            })
        };
        assert_eq!(gate.ask(program), PromptOutcome::Busy);
        assert_eq!(gate.ask(pairing), PromptOutcome::Busy);
        gate.cancel();
        assert_eq!(first.join().expect("first"), PromptOutcome::Denied);
        assert_eq!(opened.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn without_an_engine_window_a_question_needs_the_app_to_be_open() {
        let gate = Arc::new(PromptGate::default());
        assert_eq!(gate.ask(pairing), PromptOutcome::NoUiAttached);
        assert!(!gate.is_window_key(""), "the app hands out no key");
        gate.poll();
        let app = (&Arc::default(), 0);
        let window = answer(&gate, app, false);
        assert_eq!(gate.ask(pairing), PromptOutcome::Denied);
        window.join().expect("window");
        let window = answer(&gate, app, true);
        assert_eq!(
            gate.ask(pairing),
            PromptOutcome::Approved,
            "the open app asks again without a wait"
        );
        window.join().expect("window");
    }
}
