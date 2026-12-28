//! What keeps an on-demand engine (`--serve --on-demand`) running.

use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use zn_base::wake_signal::WakeSignal;

/// When the engine last did something, and how many things it is doing now.
///
/// The three local servers hold it while they answer a request. Any other module that needs the
/// engine to stay (for example a document watcher) keeps a [`BusyHold`].
#[derive(Debug)]
pub struct EngineActivity {
    origin: Instant,
    /// Milliseconds after `origin`.
    last: AtomicU64,
    holds: AtomicUsize,
    /// Wakes the loop that looks at what the servers and watchers leave for it.
    news: OnceLock<Arc<WakeSignal>>,
}

impl Default for EngineActivity {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            last: AtomicU64::new(0),
            holds: AtomicUsize::new(0),
            news: OnceLock::new(),
        }
    }
}

impl EngineActivity {
    /// Restarts the idle clock.
    pub fn touch(&self) {
        let now = u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.fetch_max(now, Ordering::SeqCst);
    }

    /// Marks the engine busy until the returned value is dropped.
    #[must_use = "the engine is only busy while the hold is alive"]
    pub fn hold(self: &Arc<Self>) -> BusyHold {
        self.holds.fetch_add(1, Ordering::SeqCst);
        self.tell();
        BusyHold(Arc::clone(self))
    }

    /// Raises `news` from now on whenever something begins or ends. Only the first call counts.
    pub fn tell_with(&self, news: Arc<WakeSignal>) {
        let _ = self.news.set(news);
    }

    /// Wakes the loop that looks at what the servers and watchers leave for it.
    pub fn tell(&self) {
        if let Some(news) = self.news.get() {
            news.raise();
        }
    }

    /// Time since the last activity ended; zero while something is held.
    pub fn idle_for(&self) -> Duration {
        if self.holds.load(Ordering::SeqCst) > 0 {
            return Duration::ZERO;
        }
        self.origin
            .elapsed()
            .saturating_sub(Duration::from_millis(self.last.load(Ordering::SeqCst)))
    }
}

/// Keeps the engine running while it is alive; see [`EngineActivity::hold`].
#[derive(Debug)]
pub struct BusyHold(Arc<EngineActivity>);

impl Drop for BusyHold {
    fn drop(&mut self) {
        // The clock restarts before the hold ends, so no reader sees the old idle time.
        self.0.touch();
        self.0.holds.fetch_sub(1, Ordering::SeqCst);
        self.0.tell();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_time_starts_when_the_last_hold_ends() {
        let activity = Arc::new(EngineActivity::default());
        let first = activity.hold();
        let second = activity.hold();
        std::thread::sleep(Duration::from_millis(60));
        drop(first);
        assert_eq!(activity.idle_for(), Duration::ZERO, "one hold is left");
        drop(second);
        assert!(
            activity.idle_for() < Duration::from_millis(50),
            "time spent busy must not count as idle"
        );
        std::thread::sleep(Duration::from_millis(60));
        assert!(activity.idle_for() >= Duration::from_millis(50));
        activity.touch();
        assert!(activity.idle_for() < Duration::from_millis(50));
    }

    #[test]
    fn a_request_wakes_the_loop_when_it_begins_and_when_it_ends() {
        let activity = Arc::new(EngineActivity::default());
        let news = Arc::new(WakeSignal::default());
        activity.tell_with(Arc::clone(&news));
        let seen = news.seen();
        let hold = activity.hold();
        let begun = news.seen();
        assert_ne!(begun, seen);
        drop(hold);
        assert_ne!(news.seen(), begun);
    }
}
