//! Wall-clock deadline for one plugin export call.
//!
//! Wasmtime's fuel only bounds how much the guest runs, not how long it waits: a plugin that
//! loops between two host imports (`timers.now`, `prefs.get`) never uses much fuel. The host
//! therefore re-arms the store's epoch deadline before every call and a watchdog thread
//! increments the engine epoch when the call overruns its wall-clock budget. The store's deadline
//! is one tick (set by `ComponentInstanceHandle::call_export`), so the increment interrupts the
//! guest as a trap; the caller reports it as a timeout. The thread is cancelled as soon as the
//! call returns.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::Duration;

use wasmtime::Engine;

use super::{kebab_case, short_iface_name, ComponentInstanceHandle, WireError, WireResult};

impl ComponentInstanceHandle {
    /// Invokes an exported component function with a wall-clock deadline (`deadline_ms`).
    pub fn call_export_within(
        &mut self,
        iface: &str,
        func_name: &str,
        args: &[serde_json::Value],
        engine: &Engine,
        deadline_ms: u64,
    ) -> WireResult {
        let (cancel_tx, cancel_rx) = std::sync::mpsc::channel::<()>();
        let fired = Arc::new(AtomicBool::new(false));
        let watchdog_fired = Arc::clone(&fired);
        let watchdog_engine = engine.clone();
        let watchdog = std::thread::Builder::new()
            .name("zn-plugin-deadline".to_owned())
            .spawn(move || {
                let timed_out = matches!(
                    cancel_rx.recv_timeout(Duration::from_millis(deadline_ms)),
                    Err(RecvTimeoutError::Timeout)
                );
                if timed_out {
                    watchdog_fired.store(true, Ordering::SeqCst);
                    watchdog_engine.increment_epoch();
                }
            });

        let result = self.call_export(iface, func_name, args);
        drop(cancel_tx);
        if let Ok(watchdog) = watchdog {
            let _ = watchdog.join();
        }
        if fired.load(Ordering::SeqCst) {
            if matches!(result, WireResult::Err(WireError::Trap { .. })) {
                return WireResult::Err(WireError::Timeout {
                    ms: deadline_ms,
                    phase: format!("{}.{}", short_iface_name(iface), kebab_case(func_name)),
                });
            }
        }
        result
    }
}
