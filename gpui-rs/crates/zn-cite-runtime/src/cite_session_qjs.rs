//! Desktop host for document citation sessions: runs `__znSession` (from
//! `js/citeproc_session.js`, installed on first use) on the persistent QuickJS worker.

use anyhow::{Result, anyhow};
use rquickjs::{CatchResultExt, Context, Function, Runtime, context::EvalOptions};

use crate::cite_session::CITEPROC_SESSION_JS;
use crate::quickjs_worker::{CiteprocWorker, Heap};
use crate::worker_health::EngineFailure;

/// Heap budget for document sessions, in the worker's `HeapMeter` bytes (real allocator bytes,
/// ~1.3x QuickJS's `memory_used_size` estimate): above it (after a collection) the least recently
/// used sessions are dropped, newest kept, until the heap fits. Measured per session: ~195 MB for
/// APA, ~250 MB for Chicago notes (two Chicago sessions must fit), a few MB for IEEE. The worker's
/// own limit is 1 GiB and above the same 640 MB it clears its style cache (and with it all but one
/// session). Checked after every operation, since the check is one atomic load.
const SESSION_MEMORY_BUDGET_BYTES: i64 = 640 * 1024 * 1024;

pub(crate) fn call(worker: &CiteprocWorker, op: &str, args_json: String) -> Result<String> {
    let op = op.to_owned();
    worker.run(move |rt, ctx, heap| {
        let mut res = run_op(ctx, &op, &args_json);
        if heap.take_timeout() {
            // Stopped mid-operation (the script could not clean up): drop the session, so the
            // next request re-opens it from scratch.
            let _ = run_op(ctx, "close", &args_json);
            return Err(EngineFailure::timed_out(heap.timeout()));
        }
        if matches!(&res, Err(e) if format!("{e:#}").contains("out of memory")) {
            // Heap exhausted: drop every session and cached engine, collect, and retry an open
            // (other operations need their session, which is gone now).
            evict_sessions(ctx, 0);
            clear_engines(ctx);
            heap.collect(rt);
            res = if op == "open" {
                run_op(ctx, &op, &args_json)
            } else {
                Err(anyhow!(
                    "ZN_SESSION_MISSING: sessions were dropped to free memory"
                ))
            };
        }
        // The heap check is one atomic load (the worker's counting allocator), so it runs after
        // every operation; the worker's shared collection / engine eviction runs after this.
        relieve(rt, ctx, heap);
        res
    })?
}

fn ensure_installed(ctx: &rquickjs::Ctx<'_>) -> Result<()> {
    let present: bool = ctx
        .eval("typeof globalThis.__znSession === 'function'")
        .catch(ctx)
        .map_err(|e| anyhow!("session check failed: {e}"))?;
    if present {
        return Ok(());
    }
    let mut opts = EvalOptions::default();
    opts.global = true;
    opts.strict = true;
    ctx.eval_with_options::<(), _>(CITEPROC_SESSION_JS, opts)
        .catch(ctx)
        .map_err(|e| anyhow!("installing citeproc_session.js failed: {e}"))
}

fn run_op(ctx: &Context, op: &str, args_json: &str) -> Result<String> {
    ctx.with(|ctx| {
        ensure_installed(&ctx)?;
        let func: Function = ctx
            .globals()
            .get("__znSession")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing global __znSession: {e}"))?;
        func.call((op.to_owned(), args_json.to_owned()))
            .catch(&ctx)
            .map_err(|e| anyhow!("{e}"))
    })
}

fn evict_sessions(ctx: &Context, keep: usize) {
    let _ = run_op(ctx, "evict", &format!("{{\"keep\":{keep}}}"));
}

fn clear_engines(ctx: &Context) {
    ctx.with(|ctx| {
        let _ = ctx.eval::<(), _>("globalThis.__znClearEngines && globalThis.__znClearEngines()");
    });
}

fn session_count(ctx: &Context) -> usize {
    run_op(ctx, "stats", "{}")
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v["sessions"].as_u64())
        .unwrap_or(0) as usize
}

fn relieve(rt: &Runtime, ctx: &Context, heap: &mut Heap) {
    // With one session left there is nothing to drop (and no reason to collect on every edit).
    if heap.used() <= SESSION_MEMORY_BUDGET_BYTES || session_count(ctx) <= 1 {
        return;
    }
    heap.collect(rt);
    while heap.used() > SESSION_MEMORY_BUDGET_BYTES {
        let n = session_count(ctx);
        if n <= 1 {
            break;
        }
        log::debug!(
            "citeproc heap {} bytes over the session budget: dropping the oldest of {n} document sessions",
            heap.used()
        );
        evict_sessions(ctx, n - 1);
        heap.collect(rt);
    }
}
