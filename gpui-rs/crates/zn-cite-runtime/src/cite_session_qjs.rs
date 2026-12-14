//! Desktop host for document citation sessions: runs `__znSession` (from
//! `js/citeproc_session.js`, installed on first use) on the persistent Brimstone worker.

use anyhow::{Result, anyhow};
use brimstone_core::runtime::Context;

use crate::cite_session::CITEPROC_SESSION_JS;
use crate::quickjs_worker::{
    CiteprocWorker, Heap, call_global_string_fn, eval_script, eval_script_map,
};
use crate::worker_health::is_out_of_memory;

/// Heap budget for document sessions in Brimstone's active semispace: above it (after a
/// collection) the least recently used sessions are dropped, newest kept, until the live heap
/// fits. Matches the worker's own `evict_engines_above` threshold inside the 512 MiB semispace.
const SESSION_MEMORY_BUDGET_BYTES: i64 = 320 * 1024 * 1024;

pub(crate) fn call(worker: &CiteprocWorker, op: &str, args_json: String) -> Result<String> {
    let op = op.to_owned();
    worker.run(move |cx, heap| {
        let mut res = run_op(cx, &op, &args_json);
        if matches!(&res, Err(e) if is_out_of_memory(e)) {
            // Heap exhausted: drop every session and cached engine, collect, and retry an open
            // (other operations need their session, which is gone now).
            evict_sessions(cx, 0);
            clear_engines(cx);
            heap.collect(cx);
            res = if op == "open" {
                run_op(cx, &op, &args_json)
            } else {
                Err(anyhow!(
                    "ZN_SESSION_MISSING: sessions were dropped to free memory"
                ))
            };
        }
        // The heap check is one pointer subtraction, so it runs after every operation; the
        // worker's shared collection / engine eviction runs after this.
        relieve(cx, heap);
        res
    })?
}

fn ensure_installed(cx: Context) -> Result<()> {
    let present = eval_script_map(
        cx,
        "session_check.js",
        "typeof globalThis.__znSession === 'function'",
        |_, v| Ok(v.is_bool() && v.as_bool()),
    )
    .map_err(|e| anyhow!("session check failed: {e}"))?;
    if present {
        return Ok(());
    }
    eval_script(cx, "citeproc_session.js", CITEPROC_SESSION_JS)
        .map_err(|e| anyhow!("installing citeproc_session.js failed: {e}"))
}

fn run_op(cx: Context, op: &str, args_json: &str) -> Result<String> {
    ensure_installed(cx)?;
    call_global_string_fn(cx, "__znSession", &[op, args_json])
}

fn evict_sessions(cx: Context, keep: usize) {
    let _ = run_op(cx, "evict", &format!("{{\"keep\":{keep}}}"));
}

fn clear_engines(cx: Context) {
    let _ = eval_script(
        cx,
        "clear_engines.js",
        "globalThis.__znClearEngines && globalThis.__znClearEngines()",
    );
}

fn session_count(cx: Context) -> usize {
    run_op(cx, "stats", "{}")
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v["sessions"].as_u64())
        .unwrap_or(0) as usize
}

fn relieve(cx: Context, heap: &mut Heap) {
    // With one session left there is nothing to drop (and no reason to collect on every edit).
    if heap.used(cx) <= SESSION_MEMORY_BUDGET_BYTES || session_count(cx) <= 1 {
        return;
    }
    heap.collect(cx);
    while heap.used(cx) > SESSION_MEMORY_BUDGET_BYTES {
        let n = session_count(cx);
        if n <= 1 {
            break;
        }
        log::debug!(
            "citeproc heap {} bytes over the session budget: dropping the oldest of {n} document sessions",
            heap.used(cx)
        );
        evict_sessions(cx, n - 1);
        heap.collect(cx);
    }
}
