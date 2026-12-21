//! Liveness, per-request time limit and failure reporting for the desktop Static Hermes
//! citeproc-js worker (`shermes_worker`).
//!
//! Each worker runs one request at a time over NDJSON v1 stdin/stdout. [`WorkerHealth`] records
//! when the current request started; past the time limit a watchdog thread kills the child process
//! (failing with [`FailureKind::TimedOut`]). Callers never block forever: they wait in short
//! slices and give up when the worker thread is gone or a request has run past the limit without
//! returning ([`FailureKind::Wedged`]), in which case the worker is marked dead and the runtime
//! starts a new one.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// Default time limit for one citeproc-js request (a very long document in a slow style takes a
/// few seconds; anything near this is a runaway style or a stuck engine).
pub(crate) const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a waiting caller checks the worker's health.
const REPLY_POLL: Duration = Duration::from_millis(200);
/// After a request was stopped, repeat the stop callback if the worker has not exited after this
/// delay.
const STOP_AGAIN_AFTER: Duration = Duration::from_secs(2);
/// How long a caller whose reply channel closed waits for a stopping worker thread to finish
/// exiting, to tell a clean exit ([`FailureKind::Stopped`]) from a crashed request.
const EXIT_SETTLE: Duration = Duration::from_millis(250);
/// A request still running this long past its limit was not stopped by the engine: the worker
/// is given up (well after several stops had their chance).
const WEDGED_AFTER_EXTRA: Duration = Duration::from_secs(5);

/// Time limit from `ZN_CITE_JS_TIMEOUT_SECS` (seconds, fractions allowed), else the default.
pub(crate) fn request_timeout_from_env() -> Duration {
    std::env::var("ZN_CITE_JS_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or(DEFAULT_REQUEST_TIMEOUT)
}

/// Why a request to a worker failed for reasons that have nothing to do with the style or the
/// items being formatted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureKind {
    /// The worker thread or child process is not running (it stopped, or never started).
    Stopped,
    /// The request panicked on the worker thread; the worker itself carries on.
    Crashed,
    /// The request ran past the time limit and the worker was stopped.
    TimedOut,
    /// A request ran far past the time limit and the worker did not stop: it is abandoned
    /// (marked dead) so a new one is started.
    Wedged,
}

#[derive(Debug)]
pub(crate) struct EngineFailure {
    pub kind: FailureKind,
    message: String,
}

impl EngineFailure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            kind,
            message: message.into(),
        })
    }

    pub fn stopped() -> anyhow::Error {
        Self::new(
            FailureKind::Stopped,
            "citeproc worker thread is no longer running",
        )
    }

    pub fn timed_out(limit: Duration) -> anyhow::Error {
        Self::new(
            FailureKind::TimedOut,
            format!(
                "citation formatting took longer than {:.0} s and was stopped",
                limit.as_secs_f64()
            ),
        )
    }
}

impl fmt::Display for EngineFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EngineFailure {}

/// The [`FailureKind`] of `err`, if it is an engine failure (anywhere in its context chain).
pub(crate) fn engine_failure(err: &anyhow::Error) -> Option<FailureKind> {
    err.chain()
        .find_map(|e| e.downcast_ref::<EngineFailure>())
        .map(|f| f.kind)
}

/// The engine hit its heap limit (matches Static Hermes and generic OOM messages).
pub(crate) fn is_out_of_memory(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("out of memory")
        || msg.contains("out of heap memory")
        || msg.contains("JS heap")
        || msg.contains("allocation failed")
}

struct Slot {
    /// Time limit for one request.
    timeout: Duration,
    /// When the running request started (`None`: idle).
    started: Option<Instant>,
    /// How often the running request was stopped (its time limit fired).
    fires: u32,
    /// A stop the worker has not cleared yet.
    pending: bool,
    /// The first stop was already turned into an error for the request.
    reported: bool,
    /// The worker thread exited.
    stopped: bool,
}

impl Slot {
    /// When the running request is (next) due to be stopped.
    fn due(&self) -> Option<Instant> {
        self.started
            .map(|t| t + self.timeout + STOP_AGAIN_AFTER * self.fires)
    }
}

/// Shared between a worker thread, its handle (callers), and its watchdog thread.
pub(crate) struct WorkerHealth {
    slot: Mutex<Slot>,
    changed: Condvar,
    alive: AtomicBool,
}

impl WorkerHealth {
    pub fn new(timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            slot: Mutex::new(Slot {
                timeout,
                started: None,
                fires: 0,
                pending: false,
                reported: false,
                stopped: false,
            }),
            changed: Condvar::new(),
            alive: AtomicBool::new(true),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn timeout(&self) -> Duration {
        self.lock().timeout
    }

    /// Whether the worker still serves requests (its thread runs and it is not wedged).
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Give up on the worker (it is replaced on the next request).
    pub fn mark_dead(&self) {
        self.alive.store(false, Ordering::SeqCst);
        self.changed.notify_all();
    }

    /// Wait up to `max_wait` for the worker thread to finish exiting. Returns `true` if stopped.
    pub fn wait_stopped(&self, max_wait: Duration) -> bool {
        let s = self.lock();
        let (s, _) = self
            .changed
            .wait_timeout_while(s, max_wait, |s| !s.stopped)
            .unwrap_or_else(|e| e.into_inner());
        s.stopped
    }

    /// Worker side: a request starts now.
    pub fn begin(&self) {
        let mut s = self.lock();
        s.started = Some(Instant::now());
        s.fires = 0;
        s.pending = false;
        s.reported = false;
        self.changed.notify_all();
    }

    /// Worker side: the request finished. Returns whether its time limit fired.
    pub fn end(&self) -> bool {
        let mut s = self.lock();
        s.started = None;
        let fired = s.fires > 0;
        s.fires = 0;
        s.pending = false;
        s.reported = false;
        self.changed.notify_all();
        fired
    }

    /// Worker side, during a request: `true` once, after the time limit first fired, so the
    /// request reports [`FailureKind::TimedOut`] exactly once.
    #[allow(dead_code)]
    pub fn take_timeout(&self) -> bool {
        let mut s = self.lock();
        if s.fires > 0 && !s.reported {
            s.reported = true;
            true
        } else {
            false
        }
    }

    /// Worker side: whether a stop was requested since the last call.
    #[allow(dead_code)]
    pub fn take_stop(&self) -> bool {
        std::mem::take(&mut self.lock().pending)
    }

    /// The running request is far past its limit: the engine failed to stop it.
    fn wedged(&self) -> bool {
        let s = self.lock();
        let limit = s.timeout * 2 + WEDGED_AFTER_EXTRA;
        s.started.is_some_and(|t| t.elapsed() > limit)
    }

    /// Caller side: wait for the reply to a request sent to this worker. Returns an
    /// [`EngineFailure`] instead of blocking when the worker is gone or wedged.
    pub fn await_reply<T>(&self, rx: &Receiver<T>) -> anyhow::Result<T> {
        loop {
            match rx.recv_timeout(REPLY_POLL) {
                Ok(v) => return Ok(v),
                Err(RecvTimeoutError::Disconnected) => {
                    // A thread that is exiting may drop the reply before it is marked dead:
                    // give it a moment, so a clean exit is not reported as a crash. A request
                    // that panicked leaves the worker running and lands here after the wait.
                    let s = self.lock();
                    let _settled = self
                        .changed
                        .wait_timeout_while(s, EXIT_SETTLE, |s| !s.stopped && self.is_alive())
                        .unwrap_or_else(|e| e.into_inner());
                    return Err(if self.is_alive() {
                        EngineFailure::new(
                            FailureKind::Crashed,
                            "the citation engine stopped unexpectedly while formatting",
                        )
                    } else {
                        EngineFailure::stopped()
                    });
                }
                Err(RecvTimeoutError::Timeout) => {
                    // The thread exited, or another caller gave up on it as wedged.
                    if !self.is_alive() {
                        return Err(EngineFailure::stopped());
                    }
                    if self.wedged() {
                        self.mark_dead();
                        log::error!(
                            "citeproc-js worker did not stop a request {:.0} s past its time limit; starting a new one",
                            self.timeout().as_secs_f64()
                        );
                        return Err(EngineFailure::new(
                            FailureKind::Wedged,
                            "the citation engine stopped responding",
                        ));
                    }
                }
            }
        }
    }

    /// Start a watchdog thread calling `stop` whenever a request runs past the limit (e.g.,
    /// killing the sidecar child process). It ends when the worker thread exits.
    pub fn spawn_watchdog(
        self: &Arc<Self>,
        name: &str,
        stop: impl Fn() + Send + 'static,
    ) -> std::io::Result<()> {
        let health = Arc::clone(self);
        thread::Builder::new()
            .name(name.to_owned())
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut s = health.lock();
                loop {
                    if s.stopped {
                        return;
                    }
                    match s.due() {
                        Some(deadline) => {
                            let now = Instant::now();
                            if now >= deadline {
                                s.fires += 1;
                                s.pending = true;
                                stop();
                            } else {
                                // Woken early by a new request or limit: the loop recomputes
                                // the deadline from the current state.
                                s = health
                                    .changed
                                    .wait_timeout(s, deadline - now)
                                    .unwrap_or_else(|e| e.into_inner())
                                    .0;
                            }
                        }
                        None => {
                            s = health.changed.wait(s).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                }
            })
            .map(|_| ())
    }
}

/// Held by the worker thread for its whole life: marks the worker dead when the thread exits,
/// normally or by a panic that escaped the request loop.
pub(crate) struct ThreadAlive(pub Arc<WorkerHealth>);

impl Drop for ThreadAlive {
    fn drop(&mut self) {
        self.0.mark_dead();
        let mut s = self.0.lock();
        s.stopped = true;
        s.started = None;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn caller_gets_an_error_when_the_worker_thread_exits() {
        let health = WorkerHealth::new(Duration::from_secs(30));
        let (tx, rx) = mpsc::channel::<u32>();
        let h = Arc::clone(&health);
        let t = thread::spawn(move || {
            let _alive = ThreadAlive(h);
            thread::sleep(Duration::from_millis(300));
            drop(tx);
        });
        let err = health.await_reply(&rx).unwrap_err();
        assert_eq!(engine_failure(&err), Some(FailureKind::Stopped), "{err:#}");
        t.join().unwrap();
        assert!(!health.is_alive());
    }

    #[test]
    fn caller_gives_up_on_a_wedged_request() {
        let health = WorkerHealth::new(Duration::from_millis(200));
        let (_tx, rx) = mpsc::channel::<u32>();
        health.begin();
        let started = Instant::now();
        let err = health.await_reply(&rx).unwrap_err();
        assert_eq!(engine_failure(&err), Some(FailureKind::Wedged), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!health.is_alive());
    }

    #[test]
    fn watchdog_fires_once_per_request_and_end_reports_it() {
        let health = WorkerHealth::new(Duration::from_millis(100));
        let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = Arc::clone(&fired);
        let alive = ThreadAlive(Arc::clone(&health));
        health
            .spawn_watchdog("test-watchdog", move || {
                f.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        for round in 1..=2 {
            health.begin();
            thread::sleep(Duration::from_millis(400));
            assert!(health.take_stop());
            assert!(!health.take_stop());
            assert!(health.take_timeout());
            assert!(!health.take_timeout(), "reported once");
            assert!(health.end());
            assert_eq!(
                fired.load(Ordering::SeqCst),
                round,
                "one stop within the grace"
            );
        }
        // A quick request is not stopped.
        health.begin();
        assert!(!health.end());
        drop(alive);
    }

    #[test]
    fn is_out_of_memory_matches_hermes_messages() {
        assert!(is_out_of_memory(&anyhow::anyhow!("out of memory")));
        assert!(is_out_of_memory(&anyhow::anyhow!("Ran out of heap memory")));
        assert!(is_out_of_memory(&anyhow::anyhow!("JS heap exhausted")));
        assert!(is_out_of_memory(&anyhow::anyhow!("allocation failed")));
        assert!(!is_out_of_memory(&anyhow::anyhow!("style syntax error")));
    }
}
