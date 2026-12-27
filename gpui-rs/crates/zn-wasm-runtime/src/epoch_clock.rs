//! The clock behind the time limits of guest code.
//!
//! Wasmtime compares a store's deadline with its engine's epoch, and something has to count that
//! epoch up. The thread that does it sleeps while no guest code runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, Thread};
use std::time::Duration;

/// Ticks while at least one [`Running`] exists.
pub(crate) struct EpochClock {
    active: Arc<AtomicUsize>,
    stopped: Arc<AtomicBool>,
    thread: Thread,
}

/// Keeps the clock ticking until it is dropped.
pub(crate) struct Running(Arc<AtomicUsize>);

impl EpochClock {
    /// Starts the clock's thread, which stops when this clock is dropped.
    pub(crate) fn start(
        name: &str,
        period: Duration,
        tick: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let active = Arc::new(AtomicUsize::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&active);
        let stop = Arc::clone(&stopped);
        let thread = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                loop {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if running.load(Ordering::Acquire) == 0 {
                        thread::park();
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        continue;
                    }
                    thread::sleep(period);
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    tick();
                }
            })?
            .thread()
            .clone();
        Ok(Self {
            active,
            stopped,
            thread,
        })
    }

    pub(crate) fn running(&self) -> Running {
        self.active.fetch_add(1, Ordering::AcqRel);
        self.thread.unpark();
        Running(Arc::clone(&self.active))
    }
}

impl Drop for EpochClock {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_ticks_only_while_something_runs() {
        let ticks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&ticks);
        let count = || ticks.load(Ordering::SeqCst);
        let period = Duration::from_millis(1);
        let clock = EpochClock::start("test-clock", period, move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })
        .expect("start");
        let wait_for_more = |from: usize| {
            while count() < from + 5 {
                thread::sleep(period);
            }
        };

        thread::sleep(Duration::from_millis(100));
        assert_eq!(count(), 0, "nothing has run yet");

        let first = clock.running();
        wait_for_more(0);
        let second = clock.running();
        drop(first);
        wait_for_more(count());

        drop(second);
        // The tick that is under way still comes; wait until the count stays flat.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut stopped_at = count();
        let mut quiet_since = std::time::Instant::now();
        while quiet_since.elapsed() < Duration::from_millis(100) {
            thread::sleep(Duration::from_millis(10));
            let now = count();
            if now != stopped_at {
                stopped_at = now;
                quiet_since = std::time::Instant::now();
                assert!(
                    std::time::Instant::now() < deadline,
                    "clock did not stop after dropping the last Running guard (count={now})"
                );
            }
        }
        assert_eq!(count(), stopped_at, "nothing runs any more");

        let _again = clock.running();
        wait_for_more(stopped_at);
    }
}
