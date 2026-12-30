//! At the start, the work behind the window waits until the window shows something. Reading a big library and starting the
//! services keep several processors busy, and drawing the first picture needs them more.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

/// A start that shows no window goes on after this time.
const LONGEST_WAIT: Duration = Duration::from_secs(2);

struct Gate {
    held: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    const fn new() -> Self {
        Self {
            held: Mutex::new(false),
            opened: Condvar::new(),
        }
    }

    fn set(&self, held: bool) {
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) = held;
        self.opened.notify_all();
    }

    fn wait(&self, longest: Duration) {
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        drop(self.opened.wait_timeout_while(held, longest, |held| *held));
    }
}

static GATE: Gate = Gate::new();

/// The program starts and will open a window.
pub fn expect() {
    GATE.set(true);
}

/// The window shows something.
pub fn shown() {
    GATE.set(false);
}

/// Wait for the first picture, on a thread that works in the background. Returns at once later on.
pub(crate) fn wait() {
    GATE.wait(LONGEST_WAIT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn work_waits_for_the_picture_but_not_for_ever() {
        let gate = Gate::new();
        let start = Instant::now();
        gate.wait(Duration::from_secs(60));
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no window is expected"
        );

        gate.set(true);
        gate.wait(Duration::from_millis(30));
        assert!(
            start.elapsed() >= Duration::from_millis(30),
            "no picture came"
        );

        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| gate.wait(Duration::from_secs(60)));
            gate.set(false);
            waiting.join().unwrap();
        });
        assert!(start.elapsed() < Duration::from_secs(30));
    }
}
