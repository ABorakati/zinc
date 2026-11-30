//! Desktop host for document citation sessions on the V8 worker: runs `__znSession` (from
//! `js/citeproc_session.js`, part of the V8 startup snapshot) with the same out-of-memory and
//! heap-budget handling as the QuickJS host (`cite_session_qjs`).

use anyhow::{Result, anyhow};

use crate::v8_worker::{V8Engine, V8Worker, is_out_of_memory};
use crate::worker_health::{FailureKind, engine_failure};

/// Heap budget for document sessions: above it (after a collection) the least recently used
/// sessions are dropped, newest kept. Measured on V8 (live heap after a full collection): one
/// APA session with a 20-citation document ~93 MB (QuickJS ~150 MB), one Chicago notes session
/// ~130 MB (QuickJS ~57 MB), IEEE / OSCOLA a few MB. 320 MB keeps three APA or two Chicago
/// documents open, like the QuickJS host's 400 MB.
const SESSION_MEMORY_BUDGET_BYTES: usize = 320 * 1024 * 1024;

pub(crate) fn call(worker: &V8Worker, op: &str, args_json: String) -> Result<String> {
    let op = op.to_owned();
    worker.run(move |engine| {
        let mut res = engine.call("__znSession", &[&op, &args_json]);
        if matches!(&res, Err(e) if engine_failure(e) == Some(FailureKind::TimedOut)) {
            // Stopped mid-operation (the script could not clean up): drop the session, so the
            // next request re-opens it from scratch.
            let _ = engine.call("__znSession", &["close", &args_json]);
            return res;
        }
        if matches!(&res, Err(e) if is_out_of_memory(e)) {
            // Heap exhausted: drop every session and cached engine, collect, and retry an open
            // (other operations need their session, which is gone now).
            evict_sessions(engine, 0);
            engine.clear_engines();
            engine.collect();
            res = if op == "open" {
                engine.call("__znSession", &[&op, &args_json])
            } else {
                Err(anyhow!(
                    "ZN_SESSION_MISSING: sessions were dropped to free memory"
                ))
            };
        }
        if op == "open" {
            relieve(engine);
        }
        res
    })?
}

fn evict_sessions(engine: &mut V8Engine, keep: usize) {
    let _ = engine.call("__znSession", &["evict", &format!("{{\"keep\":{keep}}}")]);
}

fn session_count(engine: &mut V8Engine) -> usize {
    engine
        .call("__znSession", &["stats", "{}"])
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v["sessions"].as_u64())
        .unwrap_or(0) as usize
}

fn relieve(engine: &mut V8Engine) {
    if engine.used_heap() <= SESSION_MEMORY_BUDGET_BYTES {
        return;
    }
    engine.collect();
    while engine.used_heap() > SESSION_MEMORY_BUDGET_BYTES {
        let n = session_count(engine);
        if n <= 1 {
            break;
        }
        log::debug!(
            "citeproc V8 heap {} bytes over the session budget: dropping the oldest of {n} document sessions",
            engine.used_heap()
        );
        evict_sessions(engine, n - 1);
        engine.collect();
    }
}
