//! Lets a loop sleep until there is something for it to do.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

/// Wakes the one loop that waits for it, a task or a thread.
///
/// The loop reads [`Self::seen`] before it works, and then waits for a raise since that. So a
/// raise while it works is not lost.
#[derive(Debug, Default)]
pub struct WakeSignal {
    state: Mutex<State>,
    raised: Condvar,
}

#[derive(Debug, Default)]
struct State {
    /// How many times the signal has been raised.
    version: u64,
    task: Option<Waker>,
}

impl WakeSignal {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the loop, or keeps it from going to sleep.
    pub fn raise(&self) {
        let task = {
            let mut state = self.lock();
            state.version = state.version.wrapping_add(1);
            state.task.take()
        };
        self.raised.notify_all();
        if let Some(task) = task {
            task.wake();
        }
    }

    /// What to pass to [`Self::poll_since`] or [`Self::wait_since`] after the work is done.
    pub fn seen(&self) -> u64 {
        self.lock().version
    }

    /// Ready once the signal has been raised since `seen`. Only one task can wait at a time.
    pub fn poll_since(&self, seen: u64, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.lock();
        if state.version != seen {
            return Poll::Ready(());
        }
        state.task = Some(cx.waker().clone());
        Poll::Pending
    }

    /// Blocks the thread until the signal has been raised since `seen`, but not longer than
    /// `limit`.
    pub fn wait_since(&self, seen: u64, limit: Duration) {
        let _state = self
            .raised
            .wait_timeout_while(self.lock(), limit, |state| state.version == seen)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;
    use std::time::Instant;

    use super::*;

    #[derive(Default)]
    struct CountWakes(AtomicUsize);

    impl Wake for CountWakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_task_sleeps_until_a_raise_and_does_not_miss_an_earlier_one() {
        let signal = WakeSignal::default();
        let wakes = Arc::new(CountWakes::default());
        let waker = Waker::from(Arc::clone(&wakes));
        let mut cx = Context::from_waker(&waker);

        let seen = signal.seen();
        assert_eq!(signal.poll_since(seen, &mut cx), Poll::Pending);
        assert_eq!(wakes.0.load(Ordering::SeqCst), 0);
        signal.raise();
        assert_eq!(
            wakes.0.load(Ordering::SeqCst),
            1,
            "the raise wakes the task"
        );
        assert_eq!(signal.poll_since(seen, &mut cx), Poll::Ready(()));

        let seen = signal.seen();
        signal.raise();
        assert_eq!(
            signal.poll_since(seen, &mut cx),
            Poll::Ready(()),
            "raised before the wait"
        );
    }

    #[test]
    fn a_thread_waits_for_a_raise_and_does_not_miss_an_earlier_one() {
        let signal = Arc::new(WakeSignal::default());
        let long = Duration::from_secs(30);
        let start = Instant::now();

        let seen = signal.seen();
        signal.raise();
        signal.wait_since(seen, long);

        let seen = signal.seen();
        let raiser = std::thread::spawn({
            let signal = Arc::clone(&signal);
            move || {
                std::thread::sleep(Duration::from_millis(30));
                signal.raise();
            }
        });
        signal.wait_since(seen, long);
        assert_ne!(signal.seen(), seen, "it waited for the raise");
        assert!(start.elapsed() < long);
        raiser.join().expect("raiser");

        let start = Instant::now();
        signal.wait_since(signal.seen(), Duration::from_millis(20));
        assert!(
            start.elapsed() >= Duration::from_millis(20),
            "nothing raised it"
        );
    }
}
