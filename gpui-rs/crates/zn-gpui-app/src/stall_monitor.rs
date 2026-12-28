//! Logs when the UI thread was blocked for 100 ms or more, via `log::warn!` to `zinc.log`.
//!
//! GPUI's built-in `App::start_hang_monitor` requires `gpui`'s optional `profiler` feature (not
//! enabled in default desktop builds), so this monitor provides zero-dependency stall visibility
//! across Windows, macOS, and Linux.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use gpui::{App, SendForegroundExecutor};

const PROBE_INTERVAL: Duration = Duration::from_millis(500);
const STALL_THRESHOLD: Duration = Duration::from_millis(100);
/// Ignore multi-minute jumps caused by OS sleep/hibernate or a paused debugger.
const MAX_REPORTED_STALL: Duration = Duration::from_secs(30);

static MONITOR: OnceLock<Thread> = OnceLock::new();
static RESTING: AtomicBool = AtomicBool::new(false);

/// Pauses the monitor while nobody uses the app. When that ends, it probes at once.
pub(crate) fn set_resting(resting: bool) {
    set_resting_on(&RESTING, MONITOR.get(), resting);
}

fn set_resting_on(flag: &AtomicBool, monitor: Option<&Thread>, resting: bool) {
    let was_resting = flag.swap(resting, Ordering::SeqCst);
    if was_resting && !resting && let Some(monitor) = monitor {
        monitor.unpark();
    }
}

/// Probes GPUI's foreground executor from a background thread.
pub(crate) fn start(cx: &App, quit_flag: Arc<AtomicBool>) {
    let fg = cx.foreground_executor().to_send();
    let thread = thread::Builder::new()
        .name("zinc-stall-monitor".into())
        .spawn(move || {
            run_loop(
                fg,
                &quit_flag,
                &RESTING,
                PROBE_INTERVAL,
                STALL_THRESHOLD,
                |elapsed| {
                    log::warn!(
                        "[zinc-stall] UI foreground stall detected: {:.1} ms",
                        elapsed.as_secs_f64() * 1000.0
                    );
                },
            );
        });
    if let Ok(thread) = thread {
        let _ = MONITOR.set(thread.thread().clone());
    }
}

fn run_loop(
    fg: SendForegroundExecutor,
    quit_flag: &AtomicBool,
    resting: &AtomicBool,
    probe_interval: Duration,
    stall_threshold: Duration,
    mut on_stall: impl FnMut(Duration),
) {
    let gate = Arc::new((Mutex::new(0u64), Condvar::new()));
    let mut seq = 0u64;

    loop {
        if resting.load(Ordering::SeqCst) {
            thread::park();
        } else {
            thread::sleep(probe_interval);
        }
        if quit_flag.load(Ordering::Relaxed) {
            break;
        }
        if resting.load(Ordering::SeqCst) {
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
            let (guard, timeout) = match cvar.wait_timeout(seen, Duration::from_millis(200)) {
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
            if elapsed >= stall_threshold && elapsed < MAX_REPORTED_STALL {
                on_stall(elapsed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use gpui::TestAppContext;

    use super::*;

    #[gpui::test]
    fn waking_from_rest_detects_a_foreground_stall(cx: &mut TestAppContext) {
        let resting = Arc::new(AtomicBool::new(true));
        let quit = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let fg = cx.foreground_executor().to_send();
        let thread = {
            let resting = Arc::clone(&resting);
            let quit = Arc::clone(&quit);
            thread::spawn(move || {
                run_loop(
                    fg,
                    &quit,
                    &resting,
                    Duration::from_millis(20),
                    STALL_THRESHOLD,
                    |elapsed| {
                        let _ = tx.send(elapsed);
                    },
                );
            })
        };

        // While resting, no probe runs and no stall is reported.
        thread::sleep(Duration::from_millis(40));
        cx.run_until_parked();
        assert!(
            rx.try_recv().is_err(),
            "monitor must stay quiet while resting"
        );

        // Wake the monitor and block the foreground executor longer than STALL_THRESHOLD.
        set_resting_on(&resting, Some(thread.thread()), false);
        let mut detected = None;
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(160));
            cx.run_until_parked();
            if let Ok(elapsed) = rx.recv_timeout(Duration::from_millis(50)) {
                detected = Some(elapsed);
                break;
            }
        }
        quit.store(true, Ordering::SeqCst);
        set_resting_on(&resting, Some(thread.thread()), false);
        thread.join().expect("monitor thread exited cleanly");

        let stall = detected.expect("stall monitor should report the foreground stall");
        assert!(
            stall >= STALL_THRESHOLD,
            "expected >= 100 ms stall, got {stall:?}"
        );
    }
}
