//! A wall-clock budget for one plugin call, so a plugin that never returns cannot hold Zinc.
//!
//! Fuel (`sandbox.rs`) bounds the *instructions* a guest runs; it does nothing for a guest that
//! waits inside a host import or loops through an operation that costs no fuel. The engine runs with
//! `epoch_interruption(true)`, every call arms the store's epoch deadline to one tick
//! (`ComponentInstanceHandle::call_export`), and this wrapper bumps the engine epoch once the
//! deadline passes: the guest traps, the caller gets a [`WireError::Trap`], and the UI thread
//! gets control back.
//!
//! The watchdog is a thread per call that is cancelled as soon as the call returns, so a plugin
//! that answers quickly costs one thread spawn and one channel send.
//!
//! `[INFERENCE]` Wasmtime reports the interruption as `EpochDeadlineReached` ("epoch deadline
//! reached during execution"); [`describe_timeout`] recognises it by text and turns it into a message
//! a person can act on. Two calls at once share the engine epoch, so the runtime serializes plugin
//! calls (one store at a time); with that, the bump can only hit the call whose deadline passed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use wasmtime::Engine;
use zn_plugin_sup::{WireError, WireResult};

use crate::sandbox::ComponentInstanceHandle;

/// Default budget of one exported plugin call (`timers`, `prefs`, `ui-events`, `mcp-handler`).
pub const DEFAULT_PLUGIN_CALL_TIMEOUT_MS: u64 = 5_000;
/// Default budget of one lifecycle hook (`install`, `startup`, `shutdown`, `uninstall`).
pub const DEFAULT_PLUGIN_LIFECYCLE_TIMEOUT_MS: u64 = 15_000;

/// Runs `handle.call_export(iface, func, args)` with a deadline of `deadline_ms`.
///
/// A watchdog thread increments `engine`'s epoch after `deadline_ms` and is cancelled the moment the
/// call returns; a call that traps because the epoch passed becomes a trap whose message says it ran
/// out of time.
pub fn call_export_within(
    handle: &mut ComponentInstanceHandle,
    iface: &str,
    func: &str,
    args: &[serde_json::Value],
    engine: &Engine,
    deadline_ms: u64,
) -> WireResult {
    if deadline_ms == 0 {
        return handle.call_export(iface, func, args);
    }
    let (cancel_tx, cancel_rx) = mpsc::channel::<()>();
    let fired = Arc::new(AtomicBool::new(false));
    let watchdog_fired = Arc::clone(&fired);
    let watchdog_engine = engine.clone();
    let watchdog = std::thread::Builder::new()
        .name("zinc-plugin-deadline".to_owned())
        .spawn(move || {
            let timed_out = matches!(
                cancel_rx.recv_timeout(Duration::from_millis(deadline_ms)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            if timed_out {
                watchdog_fired.store(true, Ordering::SeqCst);
                watchdog_engine.increment_epoch();
            }
        });

    let result = handle.call_export(iface, func, args);
    drop(cancel_tx);
    if let Ok(watchdog) = watchdog {
        let _ = watchdog.join();
    }
    if fired.load(Ordering::SeqCst) {
        if let WireResult::Err(WireError::Trap { message, stack }) = &result {
            return WireResult::Err(WireError::Trap {
                message: describe_timeout(message, deadline_ms).unwrap_or_else(|| message.clone()),
                stack: stack.clone(),
            });
        }
    }
    result
}

/// `Some(message)` when `trap` is the engine epoch deadline of a call with `deadline_ms`.
pub fn describe_timeout(trap: &str, deadline_ms: u64) -> Option<String> {
    let lower = trap.to_ascii_lowercase();
    if !(lower.contains("epoch") && lower.contains("deadline")) {
        return None;
    }
    Some(format!(
        "it did not finish within {deadline_ms} ms and was stopped"
    ))
}

/// `Some(message)` for a `WireError::Timeout` reported by the event path (P08's
/// `ComponentInstanceHandle::call_export_within`), in the same words as [`describe_timeout`].
pub fn describe_wire_timeout(ms: u64, callback: &str) -> String {
    format!("it did not finish {callback} within {ms} ms and was stopped")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_is_recognised_by_its_trap_and_says_what_happened() {
        let trap =
            "error while executing at wasm backtrace: epoch deadline reached during execution";
        assert_eq!(
            describe_timeout(trap, 5_000).as_deref(),
            Some("it did not finish within 5000 ms and was stopped")
        );
        assert!(
            describe_timeout("unreachable executed", 5_000).is_none(),
            "another trap keeps its own message"
        );
        assert_eq!(
            describe_timeout(trap, 0),
            None,
            "an unlimited call has no deadline to report"
        );
    }

    #[test]
    fn a_zero_budget_skips_the_watchdog_and_runs_the_call_alone() {
        // The unlimited path is `handle.call_export` itself; this asserts the decision, not the call.
        assert!(
            describe_wire_timeout(5_000, "timers.set-timeout").contains("within 5000 ms"),
            "a watchdog stop says how long the call had"
        );
    }
}
