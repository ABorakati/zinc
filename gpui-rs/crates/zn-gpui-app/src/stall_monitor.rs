//! Logs when the UI thread was blocked for 100 ms or more, via `log::warn!` to `zinc.log`.
//!
//! GPUI's built-in `App::start_hang_monitor` requires `gpui`'s optional `profiler` feature (not
//! enabled in default desktop builds), so this monitor provides zero-dependency stall visibility
//! across Windows, macOS, and Linux.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gpui::App;

const PROBE_INTERVAL: Duration = Duration::from_millis(500);
const STALL_THRESHOLD: Duration = Duration::from_millis(100);
/// Ignore multi-minute jumps caused by OS sleep/hibernate or a paused debugger.
const MAX_REPORTED_STALL: Duration = Duration::from_secs(30);

struct RestState {
    resting: Mutex<bool>,
    changed: Condvar,
}

static REST: RestState = RestState {
    resting: Mutex::new(false),
    changed: Condvar::new(),
};

/// Pauses the monitor while nobody uses the app. When that ends, it probes at once.
pub(crate) fn set_resting(resting: bool) {
    let mut guard = REST.resting.lock().unwrap_or_else(PoisonError::into_inner);
    if *guard != resting {
        *guard = resting;
        if !resting {
            REST.changed.notify_all();
        }
    }
}

/// Probes GPUI's foreground executor from a background thread.
pub(crate) fn start(cx: &App, quit_flag: Arc<AtomicBool>) {
    let fg = cx.foreground_executor().to_send();
    let _ = thread::Builder::new()
        .name("zinc-stall-monitor".into())
        .spawn(move || {
            let gate = Arc::new((Mutex::new(0u64), Condvar::new()));
            let mut seq = 0u64;

            loop {
                {
                    let mut resting = REST.resting.lock().unwrap_or_else(PoisonError::into_inner);
                    if *resting {
                        while *resting && !quit_flag.load(Ordering::Relaxed) {
                            resting = REST
                                .changed
                                .wait(resting)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                        if quit_flag.load(Ordering::Relaxed) {
                            break;
                        }
                    } else {
                        drop(resting);
                        thread::sleep(PROBE_INTERVAL);
                    }
                }
                if quit_flag.load(Ordering::Relaxed) {
                    break;
                }
                if *REST.resting.lock().unwrap_or_else(PoisonError::into_inner) {
                    continue;
                }
                seq = seq.wrapping_add(1);
                let target = seq;
                let sent_at = Instant::now();
                let gate_fg = Arc::clone(&gate);
                fg.spawn(async move {
                    let (lock, cvar) = &*gate_fg;
                    if let Ok(mut seen) = lock.lock() {
                        *seen = target;
                        cvar.notify_one();
                    }
                })
                .detach();

                let (lock, cvar) = &*gate;
                let Ok(mut seen) = lock.lock() else {
                    break;
                };
                while *seen != target && !quit_flag.load(Ordering::Relaxed) {
                    let (guard, timeout) =
                        match cvar.wait_timeout(seen, Duration::from_millis(200)) {
                            Ok(pair) => pair,
                            Err(_) => return,
                        };
                    seen = guard;
                    if timeout.timed_out() && sent_at.elapsed() >= MAX_REPORTED_STALL {
                        break;
                    }
                }
                if *seen == target {
                    let elapsed = sent_at.elapsed();
                    if elapsed >= STALL_THRESHOLD && elapsed < MAX_REPORTED_STALL {
                        log::warn!(
                            "[zinc-stall] UI foreground stall detected: {:.1} ms",
                            elapsed.as_secs_f64() * 1000.0
                        );
                    }
                }
            }
        });
}
