//! Persistent warm pure-Rust Brimstone (`brimstone_core`) background worker running `citeproc-js`.

use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use brimstone_core::common::error::FormatOptions;
use brimstone_core::common::options::OptionsBuilder;
use brimstone_core::common::wtf_8::Wtf8String;
use brimstone_core::parser::{ParseContext, analyze::analyze, parse_script, source::Source};
use brimstone_core::runtime::abstract_operations::call;
use brimstone_core::runtime::bytecode::generator::{BytecodeProgramGenerator, EmitError};
use brimstone_core::runtime::error::{BsError, type_error};
use brimstone_core::runtime::eval_result::EvalError;
use brimstone_core::runtime::gc::{GcType, HandleScopeGuard, Heap as GcHeap};
use brimstone_core::runtime::{
    BsResult, Context, ContextBuilder, EvalResult, Handle, PropertyKey, Value, get, to_string,
};

use crate::citeproc_js::{
    CITEPROC_HELPERS_JS, CITEPROC_WRAP_HEAD_JS, CITEPROC_WRAP_TAIL_JS, JsFormatOutput,
};
use crate::collation;
use crate::worker_health::{
    self, EngineFailure, ThreadAlive, WorkerHealth, is_out_of_memory as is_oom_error,
};

const WORKER_THREAD_STACK_BYTES: usize = 16 * 1024 * 1024;
/// Initial Brimstone GC heap size (must be a power of 2 >= 1 MiB). Starts small and doubles up
/// to [`BRIMSTONE_MAX_HEAP_BYTES`] as needed.
const BRIMSTONE_MIN_HEAP_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound on Brimstone's two-semispace copying GC heap (must be a power of 2 <= 4 GiB).
/// Half of this (~512 MiB) is available as the live semispace, matching the previous worker's
/// headroom for multiple cached `CSL.Engine` instances plus long documents.
const BRIMSTONE_MAX_HEAP_BYTES: usize = 1024 * 1024 * 1024;

/// Prelude evaluated before `collation::install` and `citeproc_commonjs.js`.
/// Overrides Brimstone's stdout-printing `console` with silent no-ops and removes any future
/// built-in `Intl.Collator` so Zinc's ICU4X shim provides deterministic Zotero-compatible sorting.
const BRIMSTONE_PRELUDE_JS: &str = r#"
globalThis.console = { log() {}, warn() {}, error() {}, debug() {}, info() {} };
if (typeof globalThis.dump === "undefined") {
    globalThis.dump = function() {};
}
if (typeof globalThis.Intl === "object" && globalThis.Intl !== null) {
    delete globalThis.Intl.Collator;
}
"#;

/// RAII owner for a Brimstone [`Context`] (which is `Copy` and requires an explicit `.drop()`).
pub(crate) struct OwnedContext(Context);

impl OwnedContext {
    fn new(min_heap_size: usize, max_heap_size: usize) -> Result<Self> {
        let options = OptionsBuilder::new()
            .annex_b(true)
            .min_heap_size(min_heap_size)
            .max_heap_size(max_heap_size)
            .build()
            .map_err(|e| anyhow!("invalid Brimstone heap options: {e}"))?;
        let cx = ContextBuilder::new()
            .set_options(Rc::new(options))
            .build()
            .map_err(|e| anyhow!("out of memory: Brimstone ContextBuilder::build failed: {e}"))?;
        let owned = Self(cx);
        {
            let _scope = HandleScopeGuard::new(cx);
            cx.initial_realm()
                .install_optional_globals(cx)
                .map_err(|e| anyhow!("out of memory: Brimstone Annex B init failed: {e}"))?;
        }
        Ok(owned)
    }

    #[inline]
    pub(crate) fn cx(&self) -> Context {
        self.0
    }
}

impl Drop for OwnedContext {
    fn drop(&mut self) {
        self.0.drop();
    }
}

/// Format a Brimstone [`BsError`] into an `anyhow::Error` while any thrown handle is still live.
pub(crate) fn format_bs_error(cx: Context, err: BsError) -> anyhow::Error {
    let opts = FormatOptions::new(false);
    let msg = err.format(cx, &opts);
    if matches!(err, BsError::Alloc(_) | BsError::Emit(EmitError::Alloc(_)))
        || msg.contains("Ran out of heap memory")
    {
        anyhow!("out of memory: {msg}")
    } else {
        anyhow!("{msg}")
    }
}

/// Format a Brimstone [`EvalError`] into an `anyhow::Error` while any thrown handle is still live.
pub(crate) fn format_eval_error(cx: Context, err: EvalError) -> anyhow::Error {
    format_bs_error(cx, BsError::from(err))
}

/// Evaluate a global JavaScript script and discard its completion value.
pub(crate) fn eval_script(mut cx: Context, name: &str, code: &str) -> Result<()> {
    let _scope = HandleScopeGuard::new(cx);
    let source = Source::new_for_string(name, Wtf8String::from_str(code))
        .map_err(|e| format_bs_error(cx, BsError::from(e)))?;
    cx.evaluate_script(Rc::new(source))
        .map_err(|e| format_bs_error(cx, e))
}

/// Evaluate a global JavaScript script and project its completion value before releasing handles.
pub(crate) fn eval_script_map<T>(
    mut cx: Context,
    name: &str,
    code: &str,
    map: impl FnOnce(Context, Handle<Value>) -> Result<T>,
) -> Result<T> {
    let _scope = HandleScopeGuard::new(cx);
    let result: BsResult<Handle<Value>> = (|| {
        let source = Rc::new(Source::new_for_string(name, Wtf8String::from_str(code))?);
        let pcx = ParseContext::new(source);
        let parse_result = parse_script(&pcx, cx.options.clone())?;
        let analyzed_result = analyze(parse_result)?;
        let bytecode_script = BytecodeProgramGenerator::generate_from_parse_script_result(
            cx,
            &analyzed_result,
            cx.initial_realm(),
        )?;
        let value = cx.with_initial_realm_stack_frame(cx.initial_realm_ptr(), |mut cx| {
            cx.vm().execute_script(bytecode_script)
        })?;
        cx.run_all_tasks()?;
        Ok(value)
    })();
    match result {
        Ok(value) => map(cx, value),
        Err(err) => Err(format_bs_error(cx, err)),
    }
}

/// Call `globalThis[fn_name](...args)` with string arguments and return the string result.
pub(crate) fn call_global_string_fn(
    mut cx: Context,
    fn_name: &str,
    args: &[&str],
) -> Result<String> {
    let _scope = HandleScopeGuard::new(cx);
    let result: EvalResult<String> =
        cx.with_initial_realm_stack_frame(cx.initial_realm_ptr(), |mut cx| {
            let global = cx.initial_realm().global_object().as_object();
            let name_str = cx.alloc_string(fn_name)?;
            let name_key = PropertyKey::string_handle(cx, name_str)?;
            let func = get(cx, global, name_key)?;
            if func.is_undefined() {
                return type_error(cx, &format!("missing global {fn_name}"));
            }

            let mut js_args = Vec::with_capacity(args.len());
            for &arg in args {
                js_args.push(cx.alloc_string(arg)?.as_value());
            }

            let ret = call(cx, func, global.as_value(), &js_args)?;
            let ret_str = to_string(cx, ret)?;
            let rust_str = ret_str.format()?;
            Ok(rust_str)
        });
    match result {
        Ok(s) => {
            if let Err(err) = cx.run_all_tasks() {
                return Err(format_eval_error(cx, err));
            }
            Ok(s)
        }
        Err(err) => Err(format_eval_error(cx, err)),
    }
}

/// When the worker collects garbage and drops its cached engines (see [`relieve_memory`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct MemoryPolicy {
    /// Collect once the active semispace has grown this much past the previous collection.
    pub gc_garbage_trigger: i64,
    /// After a collection, drop the cached engines if live bytes are still above this.
    pub evict_engines_above: i64,
}

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            gc_garbage_trigger: 128 * 1024 * 1024,
            evict_engines_above: 320 * 1024 * 1024,
        }
    }
}

/// The worker's heap bookkeeping: live bytes left by the last collection and the eviction policy.
/// Shared by plain format requests and document sessions (`cite_session_qjs`).
pub(crate) struct Heap {
    baseline: i64,
    policy: MemoryPolicy,
}

impl Heap {
    /// Bytes currently allocated in Brimstone's active semispace (one pointer subtraction).
    pub fn used(&self, cx: Context) -> i64 {
        cx.heap.bytes_allocated() as i64
    }

    /// Run a full copying collection and remember the live size it leaves.
    pub fn collect(&mut self, cx: Context) {
        GcHeap::run_gc(cx, GcType::Normal);
        self.baseline = self.used(cx);
    }
}

type WorkerJob = Box<dyn FnOnce(Context, &mut Heap) + Send>;

enum WorkerRequest {
    FormatItems {
        style_xml: String,
        locale_xml: String,
        items_json: String,
        mode: String,
        output_format: String,
        reply: Sender<Result<JsFormatOutput>>,
    },
    FormatDocument {
        style_xml: String,
        locale_xml: String,
        items_json: String,
        clusters_json: String,
        output_format: String,
        reply: Sender<Result<JsFormatOutput>>,
    },
    /// Number of `CSL.Engine`s built so far (tests only).
    #[cfg(test)]
    EngineBuilds(Sender<u64>),
    /// Run a closure on the worker thread with its Brimstone context and heap bookkeeping
    /// (document citation sessions, `cite_session_qjs`). The closure sends its own reply.
    Run(WorkerJob),
    Shutdown,
}

/// One small item formatted by [`CiteprocWorker::prewarm`]: building the engine is most of the
/// cost, and the first cluster / bibliography pass warms the rest.
const PREWARM_ITEMS_JSON: &str = r#"[{"id":"zn-prewarm","type":"article-journal","title":"Warm-up","author":[{"family":"Zinc","given":"A"}],"container-title":"Journal","issued":{"date-parts":[[2024]]}}]"#;

/// Handle to a persistent warm Brimstone thread hosting `citeproc-js` + an LRU cache of
/// compiled `CSL.Engine` instances (cap 8).
pub(crate) struct CiteprocWorker {
    tx: Mutex<Sender<WorkerRequest>>,
    health: Arc<WorkerHealth>,
}

impl CiteprocWorker {
    /// Spawn the persistent Brimstone worker thread, loading `citeproc_commonjs.js` once.
    /// Each request may run for `timeout` before the caller considers the worker wedged.
    pub fn spawn(citeproc_js_path: &Path, timeout: Duration) -> Result<Self> {
        Self::spawn_with_limits(citeproc_js_path, MemoryPolicy::default(), timeout)
    }

    /// Spawn with an explicit [`MemoryPolicy`] (tests use tiny thresholds).
    #[cfg(test)]
    pub(crate) fn spawn_with_policy(citeproc_js_path: &Path, policy: MemoryPolicy) -> Result<Self> {
        Self::spawn_with_limits(
            citeproc_js_path,
            policy,
            worker_health::DEFAULT_REQUEST_TIMEOUT,
        )
    }

    /// Spawn with an explicit [`MemoryPolicy`] and per-request time limit.
    pub(crate) fn spawn_with_limits(
        citeproc_js_path: &Path,
        policy: MemoryPolicy,
        timeout: Duration,
    ) -> Result<Self> {
        let citeproc_source = fs::read_to_string(citeproc_js_path).with_context(|| {
            format!(
                "failed to read citeproc-js bundle at {}",
                citeproc_js_path.display()
            )
        })?;

        let (tx, rx) = mpsc::channel::<WorkerRequest>();
        let (init_tx, init_rx) = mpsc::channel::<Result<()>>();
        let health = WorkerHealth::new(timeout);
        let thread_health = Arc::clone(&health);

        thread::Builder::new()
            .name("zn-citeproc-brimstone".to_owned())
            .stack_size(WORKER_THREAD_STACK_BYTES)
            .spawn(move || {
                // Dropped last: marks the worker dead however the thread ends.
                let _alive = ThreadAlive(Arc::clone(&thread_health));
                let owned_cx = match init_brimstone_context(&citeproc_source) {
                    Ok(started) => started,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };
                let cx = owned_cx.cx();
                let _ = init_tx.send(Ok(()));
                let mut heap = Heap {
                    baseline: cx.heap.bytes_allocated() as i64,
                    policy,
                };
                while let Ok(req) = rx.recv() {
                    if matches!(req, WorkerRequest::Shutdown) {
                        break;
                    }
                    thread_health.begin();
                    // A panic fails only this request (its reply channel is dropped, so the
                    // caller gets an error); the worker keeps serving.
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        serve(req, cx, &mut heap)
                    }));
                    let _ = thread_health.end();
                    if let Err(payload) = &outcome {
                        log::error!(
                            "citeproc-js request failed unexpectedly: {}",
                            worker_health::panic_message(payload.as_ref())
                        );
                        clear_engine_cache(cx);
                    }
                }
            })
            .context("failed to spawn zn-citeproc-brimstone worker thread")?;

        init_rx
            .recv()
            .map_err(|_| anyhow!("zn-citeproc-brimstone worker thread exited during startup"))??;

        Ok(Self {
            tx: Mutex::new(tx),
            health,
        })
    }

    pub fn format_items(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        mode: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        let (reply_tx, reply_rx) = mpsc::channel();
        {
            let guard = self
                .tx
                .lock()
                .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?;
            guard
                .send(WorkerRequest::FormatItems {
                    style_xml: style_xml.to_owned(),
                    locale_xml: locale_xml.to_owned(),
                    items_json: items_json.to_owned(),
                    mode: mode.to_owned(),
                    output_format: output_format.to_owned(),
                    reply: reply_tx,
                })
                .map_err(|_| self.stopped())?;
        }
        self.health.await_reply(&reply_rx)?
    }

    /// Queue a warm-up for `style_xml` + `locale_xml` and return at once: the worker builds (and
    /// caches) the `CSL.Engine` and formats one small item. Requests run in order on the worker,
    /// so a format request sent after this reuses the warm engine. Cheap when already warm (a
    /// cache hit); goes through the same out-of-memory handling as any request.
    pub fn prewarm(&self, style_xml: &str, locale_xml: &str) -> Result<()> {
        // Nobody waits for the answer: the worker ignores a dropped reply channel.
        let (reply_tx, _reply_rx) = mpsc::channel();
        let guard = self
            .tx
            .lock()
            .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?;
        guard
            .send(WorkerRequest::FormatItems {
                style_xml: style_xml.to_owned(),
                locale_xml: locale_xml.to_owned(),
                items_json: PREWARM_ITEMS_JSON.to_owned(),
                mode: "both".to_owned(),
                output_format: "text".to_owned(),
                reply: reply_tx,
            })
            .map_err(|_| self.stopped())
    }

    /// `CSL.Engine`s built so far; waits for every request queued before it.
    #[cfg(test)]
    pub fn engine_builds(&self) -> u64 {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .lock()
            .unwrap()
            .send(WorkerRequest::EngineBuilds(reply_tx))
            .unwrap();
        self.health.await_reply(&reply_rx).unwrap()
    }

    pub fn format_document(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        clusters_json: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        let (reply_tx, reply_rx) = mpsc::channel();
        {
            let guard = self
                .tx
                .lock()
                .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?;
            guard
                .send(WorkerRequest::FormatDocument {
                    style_xml: style_xml.to_owned(),
                    locale_xml: locale_xml.to_owned(),
                    items_json: items_json.to_owned(),
                    clusters_json: clusters_json.to_owned(),
                    output_format: output_format.to_owned(),
                    reply: reply_tx,
                })
                .map_err(|_| self.stopped())?;
        }
        self.health.await_reply(&reply_rx)?
    }

    /// Run `f` on the worker thread (which owns the Brimstone context) and wait for its result.
    pub(crate) fn run<R, F>(&self, f: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(Context, &mut Heap) -> R + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::channel();
        {
            let guard = self
                .tx
                .lock()
                .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?;
            guard
                .send(WorkerRequest::Run(Box::new(move |cx, heap| {
                    let _ = reply_tx.send(f(cx, heap));
                })))
                .map_err(|_| self.stopped())?;
        }
        self.health.await_reply(&reply_rx)
    }

    /// Whether the worker still serves requests.
    pub fn is_alive(&self) -> bool {
        self.health.is_alive()
    }

    /// Change the per-request time limit (tests).
    #[cfg(test)]
    pub fn set_timeout_for_test(&self, timeout: Duration) {
        self.health.set_timeout(timeout);
    }

    fn stopped(&self) -> anyhow::Error {
        self.health.mark_dead();
        EngineFailure::stopped()
    }

    /// Stop the worker thread and wait until it has exited (tests: a dead worker).
    #[cfg(test)]
    pub fn shut_down_for_test(&self) {
        let _ = self.tx.lock().unwrap().send(WorkerRequest::Shutdown);
        while self.health.is_alive() {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for CiteprocWorker {
    fn drop(&mut self) {
        if let Ok(guard) = self.tx.lock() {
            let _ = guard.send(WorkerRequest::Shutdown);
        }
    }
}

/// Legacy bytecode cache entry point kept for API compatibility; Brimstone parses and executes
/// `citeproc_commonjs.js` directly on the persistent worker thread without `.qbc` bytecode files.
pub fn compile_bytecode_cache(_js_source: &str) -> Result<Vec<u8>> {
    Err(anyhow!(
        "precompiled QuickJS bytecode is not used by the native Brimstone engine"
    ))
}

fn init_brimstone_context(citeproc_source: &str) -> Result<OwnedContext> {
    let owned_cx = OwnedContext::new(BRIMSTONE_MIN_HEAP_BYTES, BRIMSTONE_MAX_HEAP_BYTES)?;
    let cx = owned_cx.cx();

    // 1. Silence stdout console logging and clear any built-in Intl.Collator before our shim.
    eval_script(cx, "brimstone_prelude.js", BRIMSTONE_PRELUDE_JS)
        .context("Brimstone prelude init failed")?;

    // 2. Unicode collation (ICU4X) behind localeCompare / Intl.Collator, so citeproc-js sorts
    //    bibliographies as Zotero does.
    collation::install(cx).context("installing the collation shim failed")?;

    // 3. Load citeproc_commonjs.js inside the shared wrapper so globalThis.CSL is published.
    let loader_script = format!("{CITEPROC_WRAP_HEAD_JS}{citeproc_source}{CITEPROC_WRAP_TAIL_JS}");
    eval_script(cx, "citeproc_commonjs.js", &loader_script)
        .context("loading citeproc_commonjs.js failed")?;

    // 4. Install LRU engine cache (cap 8) + formatting helpers.
    eval_script(cx, "citeproc_helpers.js", CITEPROC_HELPERS_JS)
        .context("installing __znFormatItems helpers failed")?;

    Ok(owned_cx)
}

/// Handle one request on the worker thread (`Shutdown` is handled by the loop).
fn serve(req: WorkerRequest, cx: Context, heap: &mut Heap) {
    match req {
        WorkerRequest::FormatItems {
            style_xml,
            locale_xml,
            items_json,
            mode,
            output_format,
            reply,
        } => {
            let res = format_with_retry(cx, heap, || {
                call_zn_format_items(
                    cx,
                    &style_xml,
                    &locale_xml,
                    &items_json,
                    &mode,
                    &output_format,
                )
            });
            let _ = reply.send(res);
        }
        WorkerRequest::FormatDocument {
            style_xml,
            locale_xml,
            items_json,
            clusters_json,
            output_format,
            reply,
        } => {
            let res = format_with_retry(cx, heap, || {
                call_zn_format_document(
                    cx,
                    &style_xml,
                    &locale_xml,
                    &items_json,
                    &clusters_json,
                    &output_format,
                )
            });
            let _ = reply.send(res);
        }
        #[cfg(test)]
        WorkerRequest::EngineBuilds(reply) => {
            let n = eval_script_map(
                cx,
                "engine_builds.js",
                "globalThis.__znEngineBuilds()",
                |_, v| Ok(if v.is_number() { v.as_number() } else { -1.0 }),
            )
            .unwrap_or(-1.0);
            let _ = reply.send(n as u64);
        }
        WorkerRequest::Run(job) => {
            // The job handles its own out-of-memory retry and session budget; the shared
            // collection / eviction runs after it.
            job(cx, heap);
            relieve_memory(cx, heap, false);
        }
        WorkerRequest::Shutdown => {}
    }
}

/// Run a format call; on out of memory drop cached engines, collect and retry once.
fn format_with_retry(
    cx: Context,
    heap: &mut Heap,
    call: impl Fn() -> Result<JsFormatOutput>,
) -> Result<JsFormatOutput> {
    let mut res = call();
    if is_out_of_memory(&res) {
        // Heap exhausted: drop cached engines, collect, retry once.
        relieve_memory(cx, heap, true);
        res = call();
    }
    relieve_memory(cx, heap, false);
    res
}

/// Drop cached `CSL.Engine`s (document sessions stay).
pub(crate) fn clear_engine_cache(cx: Context) {
    let _ = eval_script(
        cx,
        "clear_engine_cache.js",
        "globalThis.__znClearEngineCache && globalThis.__znClearEngineCache()",
    );
}

fn is_out_of_memory(res: &Result<JsFormatOutput>) -> bool {
    matches!(res, Err(e) if is_oom_error(e))
}

/// Keep Brimstone's heap healthy between requests; runs after every request (the check is one
/// pointer subtraction). Once the active semispace grows `gc_garbage_trigger` past the previous
/// collection, we run a full copying GC; if live bytes still exceed `evict_engines_above` (many
/// styles cached), cached engines are dropped too. `force_evict` is the out-of-memory retry path.
fn relieve_memory(cx: Context, heap: &mut Heap, force_evict: bool) {
    let before = heap.used(cx);
    if !force_evict && before < heap.baseline + heap.policy.gc_garbage_trigger {
        return;
    }
    heap.collect(cx);
    if force_evict || heap.used(cx) > heap.policy.evict_engines_above {
        let _ = eval_script(
            cx,
            "clear_engines.js",
            "globalThis.__znClearEngines && globalThis.__znClearEngines()",
        );
        heap.collect(cx);
    }
    log::debug!(
        "citeproc heap: {before} -> {} bytes (evict={force_evict})",
        heap.used(cx)
    );
}

fn call_zn_format_items(
    cx: Context,
    style_xml: &str,
    locale_xml: &str,
    items_json: &str,
    mode: &str,
    output_format: &str,
) -> Result<JsFormatOutput> {
    let raw_json = call_global_string_fn(
        cx,
        "__znFormatItems",
        &[style_xml, locale_xml, items_json, mode, output_format],
    )
    .map_err(|e| anyhow!("__znFormatItems threw JS error: {e}"))?;
    serde_json::from_str(&raw_json)
        .with_context(|| format!("failed to parse __znFormatItems JSON output: {raw_json}"))
}

fn call_zn_format_document(
    cx: Context,
    style_xml: &str,
    locale_xml: &str,
    items_json: &str,
    clusters_json: &str,
    output_format: &str,
) -> Result<JsFormatOutput> {
    let raw_json = call_global_string_fn(
        cx,
        "__znFormatDocument",
        &[
            style_xml,
            locale_xml,
            items_json,
            clusters_json,
            output_format,
        ],
    )
    .map_err(|e| anyhow!("__znFormatDocument threw JS error: {e}"))?;
    serde_json::from_str(&raw_json)
        .with_context(|| format!("failed to parse __znFormatDocument JSON output: {raw_json}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    const GOLDEN: &str = include_str!("../js/citeproc_golden.json");
    const APA: &str = include_str!("../tests/fixtures/apa.csl");
    const VANCOUVER: &str = include_str!("../tests/fixtures/vancouver.csl");
    const LOCALE: &str = include_str!("../tests/fixtures/locales-en-US.xml");

    fn require_citeproc_path() -> Option<PathBuf> {
        crate::require_citeproc_path()
    }

    /// Always runs without `citeproc_commonjs.js`: verifies Brimstone context setup, Annex B
    /// (`String.prototype.substr`), ICU4X collation bridge, global function calls, error
    /// formatting, and bounded-heap `AllocError` OOM recovery.
    #[test]
    fn brimstone_context_bridge_collation_and_oom_recovery() {
        let owned = OwnedContext::new(4 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
        let cx = owned.cx();

        eval_script(cx, "prelude.js", BRIMSTONE_PRELUDE_JS).unwrap();
        collation::install(cx).unwrap();

        // Annex B `substr` + ICU4X collation through both Intl.Collator and localeCompare.
        eval_script(
            cx,
            "bridge_test.js",
            r#"
            globalThis.__znTestEcho = function(a, b) {
                var c = new Intl.Collator("en-US", {
                    sensitivity: "base",
                    numeric: true,
                    ignorePunctuation: true,
                });
                var sv = new Intl.Collator("sv", { sensitivity: "base" });
                return JSON.stringify({
                    sub: "abcdef".substr(1, 3),
                    num: c.compare("author2", "author10"),
                    ang: c.compare("ångström", "zoe"),
                    sv: sv.compare("å", "z"),
                    lc: "élise".localeCompare("elise", "en-US", { sensitivity: "base" }),
                    joined: a + ":" + b,
                });
            };
            "#,
        )
        .unwrap();

        let raw = call_global_string_fn(cx, "__znTestEcho", &["hello", "world"]).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["sub"], "bcd");
        assert_eq!(parsed["num"], -1);
        assert_eq!(parsed["ang"], -1);
        assert_eq!(parsed["sv"], 1);
        assert_eq!(parsed["lc"], 0);
        assert_eq!(parsed["joined"], "hello:world");

        // Thrown JS Error preserves its message.
        let err = eval_script(cx, "throw.js", "throw new Error('custom js failure');").unwrap_err();
        assert!(format!("{err:#}").contains("custom js failure"), "{err:#}");

        // Bounded heap returns a clean OOM error instead of panicking, and GC recovers.
        let oom = eval_script(
            cx,
            "oom.js",
            "(function() { var a = []; for (var i = 0; i < 10000000; i++) a.push('xxxxxxxxxx' + i); })();",
        )
        .unwrap_err();
        assert!(
            is_oom_error(&oom),
            "expected out-of-memory error, got: {oom:#}"
        );

        GcHeap::run_gc(cx, GcType::Normal);
        let recovered = call_global_string_fn(cx, "__znTestEcho", &["ok", "after"]).unwrap();
        assert!(recovered.contains("ok:after"), "{recovered}");
    }

    /// Format every golden case and compare with the output recorded from the browser glue.
    fn assert_matches_golden(worker: &CiteprocWorker) {
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();
        let clusters = golden["clusters"].to_string();
        for (style_name, xml) in [("apa", APA), ("vancouver", VANCOUVER)] {
            for fmt in ["text", "html"] {
                let exp_items = &golden["expected"][format!("{style_name}/{fmt}/items")];
                let got = worker
                    .format_items(xml, LOCALE, &items, "both", fmt)
                    .unwrap();
                assert_eq!(
                    got.citations,
                    exp_items["citations"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect::<Vec<_>>(),
                    "{style_name}/{fmt}/items citations"
                );
                assert_eq!(
                    got.bibliography,
                    exp_items["bibliography"].as_str().unwrap(),
                    "{style_name}/{fmt}/items bibliography"
                );

                let exp_doc = &golden["expected"][format!("{style_name}/{fmt}/document")];
                let got = worker
                    .format_document(xml, LOCALE, &items, &clusters, fmt)
                    .unwrap();
                assert_eq!(
                    got.citations,
                    exp_doc["citations"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect::<Vec<_>>(),
                    "{style_name}/{fmt}/document citations"
                );
                assert_eq!(
                    got.bibliography,
                    exp_doc["bibliography"].as_str().unwrap(),
                    "{style_name}/{fmt}/document bibliography"
                );
            }
        }
    }

    #[test]
    fn source_and_cached_workers_match_browser_golden_output() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let worker = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        assert_matches_golden(&worker);
    }

    /// Bibliography and citation sort order must match citeproc-js on a real ICU engine (oracle
    /// recorded by `js/citeproc_collation.test.ts` under Bun).
    #[test]
    fn collation_matches_icu_oracle() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let golden: serde_json::Value =
            serde_json::from_str(include_str!("../js/citeproc_collation_golden.json")).unwrap();
        let items = golden["items"].to_string();
        let expected = &golden["expected"];
        let worker = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        let got = worker
            .format_items(APA, LOCALE, &items, "both", "text")
            .unwrap();
        let order: Vec<&str> = got
            .bibliography
            .lines()
            .map(|l| l.split(',').next().unwrap_or(""))
            .collect();
        let want: Vec<&str> = golden["order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(order, want, "bibliography order");
        assert_eq!(got.bibliography, expected["bibliography"].as_str().unwrap());
        assert_eq!(got.citations, [expected["citations"][0].as_str().unwrap()]);
    }

    #[test]
    fn prewarm_builds_the_engine_once_and_leaves_output_unchanged() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();
        let w = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        assert_eq!(w.engine_builds(), 0);
        w.prewarm(APA, LOCALE).unwrap();
        w.prewarm(APA, LOCALE).unwrap();
        assert_eq!(
            w.engine_builds(),
            1,
            "prewarm builds the engine; a second prewarm reuses it"
        );
        let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        assert_eq!(
            w.engine_builds(),
            1,
            "format after prewarm must not rebuild the engine"
        );
        let exp = &golden["expected"]["apa/text/items"];
        assert_eq!(
            got.citations,
            serde_json::from_value::<Vec<String>>(exp["citations"].clone()).unwrap()
        );
        assert_eq!(got.bibliography, exp["bibliography"].as_str().unwrap());
        // The warm-up item leaves no trace in any later output.
        assert_matches_golden(&w);
        assert_eq!(w.engine_builds(), 2, "only vancouver is new");
    }

    const IEEE: &str = include_str!("../tests/fixtures/ieee.csl");
    const CHICAGO_NOTE: &str = include_str!("../tests/fixtures/chicago-note.csl");

    fn all_outputs(
        w: &CiteprocWorker,
        items: &str,
        clusters: &str,
    ) -> Vec<(String, Vec<String>, String)> {
        let mut out = Vec::new();
        for (name, xml) in [
            ("apa", APA),
            ("vancouver", VANCOUVER),
            ("ieee", IEEE),
            ("chicago-note", CHICAGO_NOTE),
        ] {
            for fmt in ["text", "html"] {
                let a = w.format_items(xml, LOCALE, items, "both", fmt).unwrap();
                out.push((format!("{name}/{fmt}/items"), a.citations, a.bibliography));
                let d = w
                    .format_document(xml, LOCALE, items, clusters, fmt)
                    .unwrap();
                out.push((
                    format!("{name}/{fmt}/document"),
                    d.citations,
                    d.bibliography,
                ));
            }
        }
        out
    }

    fn eval_on_worker(w: &CiteprocWorker, js: &'static str) -> bool {
        w.run(move |cx, _| {
            eval_script_map(cx, "test.js", js, |_, v| Ok(v.is_bool() && v.as_bool())).unwrap()
        })
        .unwrap()
    }

    /// The macro index in `citeproc_helpers.js` changes speed only: every style formats exactly
    /// as with citeproc-js's own tree walk.
    #[test]
    fn macro_index_leaves_output_identical_from_source() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let mut items: Vec<serde_json::Value> = golden["items"].as_array().unwrap().clone();
        items.extend(serde_json::from_str::<Vec<serde_json::Value>>(&synthetic_items(8)).unwrap());
        let ids: Vec<String> = items
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_owned())
            .collect();
        let clusters = serde_json::json!([
            [ids[0]],
            [ids[1], ids[0]],
            [ids[0]],
            [ids[2], ids[3], ids[4]],
            [ids[2]],
            [ids[5]],
            [ids[6], ids[7]],
            [ids[1]],
            [ids[8], ids[9]],
            [ids[9]],
        ]);
        let (items, clusters) = (serde_json::to_string(&items).unwrap(), clusters.to_string());

        // This checks output, not speed: the unindexed tree walk on a busy CI machine can take
        // longer than the app's per-request limit, so allow more time per call here.
        let w = CiteprocWorker::spawn_with_limits(
            &path,
            MemoryPolicy::default(),
            Duration::from_secs(300),
        )
        .unwrap();
        assert!(eval_on_worker(
            &w,
            "typeof CSL.XmlJSON.prototype.getNodesByName.__znUnindexed === 'function'"
        ));
        let indexed = all_outputs(&w, &items, &clusters);
        assert!(eval_on_worker(
            &w,
            "CSL.XmlJSON.prototype.getNodesByName = CSL.XmlJSON.prototype.getNodesByName.__znUnindexed; \
             __znClearEngines(); true"
        ));
        let walked = all_outputs(&w, &items, &clusters);
        assert_eq!(indexed.len(), walked.len());
        for (a, b) in indexed.iter().zip(&walked) {
            assert_eq!(a, b, "{} differs with the macro index", a.0);
            assert!(
                !a.1.is_empty() && !a.2.is_empty(),
                "{} formatted nothing",
                a.0
            );
        }
    }

    /// Collection and engine eviction run after format requests and after session jobs alike.
    #[test]
    fn memory_policy_evicts_cached_engines() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();

        // Default policy: one APA engine stays cached across requests.
        let w = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        for _ in 0..3 {
            w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        }
        assert_eq!(w.engine_builds(), 1);

        // Any heap is "too big": every request collects and drops the cached engines.
        let tiny = MemoryPolicy {
            gc_garbage_trigger: 0,
            evict_engines_above: 0,
        };
        let w = CiteprocWorker::spawn_with_policy(&path, tiny).unwrap();
        let exp = &golden["expected"]["apa/text/items"];
        for n in 1..=3 {
            let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
            assert_eq!(got.bibliography, exp["bibliography"].as_str().unwrap());
            assert_eq!(w.engine_builds(), n, "engine evicted after each request");
        }
        let doc_clusters = golden["clusters"].to_string();
        w.format_document(APA, LOCALE, &items, &doc_clusters, "text")
            .unwrap();
        assert_eq!(w.engine_builds(), 4);
        let before = w.run(|cx, heap| heap.used(cx)).unwrap();
        assert!(
            before < 100 * 1024 * 1024,
            "engines were freed: {before} bytes"
        );

        // A job on the worker (as document sessions run) is followed by the same check.
        let js_items = items.clone();
        w.run(move |cx, _| {
            call_global_string_fn(
                cx,
                "__znFormatItems",
                &[APA, LOCALE, &js_items, "both", "text"],
            )
            .unwrap();
        })
        .unwrap();
        assert_eq!(w.engine_builds(), 5);
        w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        assert_eq!(
            w.engine_builds(),
            6,
            "the job's engine was evicted after it"
        );
    }

    /// Timing only: `cargo test -p zn-cite-runtime --lib cold_first_citation_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn cold_first_citation_timing() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let items = serde_json::to_string(
            &serde_json::from_str::<serde_json::Value>(GOLDEN).unwrap()["items"],
        )
        .unwrap();
        let t = Instant::now();
        let w = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        let spawn = t.elapsed();
        w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        let t2 = Instant::now();
        w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        println!(
            "  warm second call: {:.1} ms",
            t2.elapsed().as_secs_f64() * 1e3
        );
        println!(
            "brimstone source: spawn {:.1} ms, first citation total {:.1} ms",
            spawn.as_secs_f64() * 1e3,
            t.elapsed().as_secs_f64() * 1e3,
        );
    }

    /// `n` distinct journal articles, CSL-JSON.
    fn synthetic_items(n: usize) -> String {
        let items: Vec<serde_json::Value> = (0..n)
            .map(|i| {
                serde_json::json!({
                    "id": format!("ITEM{i:04}"),
                    "type": "article-journal",
                    "title": format!("Outcomes of procedure {i} in a cohort study"),
                    "author": [
                        {"family": format!("Author{}", (i * 7919) % 97), "given": "Jane"},
                        {"family": "Jones", "given": "Alan B"},
                    ],
                    "container-title": "Journal of Studies",
                    "volume": (i % 40 + 1).to_string(),
                    "page": format!("{}-{}", i * 10 + 1, i * 10 + 9),
                    "issued": {"date-parts": [[1990 + (i % 30) as i64]]},
                    "DOI": format!("10.1000/item{i}"),
                })
            })
            .collect();
        serde_json::to_string(&items).unwrap()
    }

    fn golden_items() -> String {
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        golden["items"].to_string()
    }

    /// A job that panics fails with an error; the worker survives and keeps formatting.
    #[test]
    fn panicking_job_fails_alone_and_worker_keeps_working() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let w = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        let items = golden_items();
        let want = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        for _ in 0..2 {
            let err = w
                .run(|_, _| -> u32 { panic!("boom (expected by this test)") })
                .unwrap_err();
            assert_eq!(
                worker_health::engine_failure(&err),
                Some(worker_health::FailureKind::Crashed),
                "{err:#}"
            );
            assert!(w.is_alive());
            let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
            assert_eq!(got.bibliography, want.bibliography);
        }
    }

    /// A runaway request triggers `FailureKind::Wedged` and marks the worker dead so the runtime
    /// replaces it without blocking callers; a fresh worker formats cleanly.
    #[test]
    fn runaway_request_is_stopped_and_next_request_works() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let generous = Duration::from_secs(120);
        let limit = Duration::from_millis(200);
        let w =
            CiteprocWorker::spawn_with_limits(&path, MemoryPolicy::default(), generous).unwrap();
        let items = golden_items();
        let want = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        w.set_timeout_for_test(limit);

        // Stall longer than the wedged threshold (2 * 200 ms + 5 s = 5.4 s), then exit cleanly
        // so the abandoned worker thread does not spin forever in the test process.
        assert!(eval_on_worker(
            &w,
            "globalThis.__znFormatItems = function() { \
                const until = Date.now() + 7500; \
                while (Date.now() < until) {} \
             }; true"
        ));
        let t = Instant::now();
        let err = w
            .format_items(APA, LOCALE, &items, "both", "text")
            .unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(worker_health::FailureKind::Wedged),
            "{err:#}"
        );
        assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
        assert!(!w.is_alive(), "wedged worker must be marked dead");

        let fresh =
            CiteprocWorker::spawn_with_limits(&path, MemoryPolicy::default(), generous).unwrap();
        let got = fresh
            .format_items(APA, LOCALE, &items, "both", "text")
            .unwrap();
        assert_eq!(got.bibliography, want.bibliography);
        assert!(fresh.is_alive());
    }

    /// A worker whose thread exited answers every request with an error instead of hanging.
    #[test]
    fn stopped_worker_answers_with_an_error() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let w = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        w.shut_down_for_test();
        let err = w
            .format_items(APA, LOCALE, "[]", "both", "text")
            .unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(worker_health::FailureKind::Stopped),
            "{err:#}"
        );
        assert!(w.run(|_, _| ()).is_err());
    }

    /// Timing only (`--release`): first APA citation from source, warm 3-item APA,
    /// 50-item APA bibliography.
    /// `cargo test --release -p zn-cite-runtime --lib apa_request_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn apa_request_timing() {
        let Some(path) = require_citeproc_path() else {
            return;
        };
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let one = synthetic_items(1);
        let three = synthetic_items(3);
        let fifty = synthetic_items(50);
        let t = Instant::now();
        let w = CiteprocWorker::spawn(&path, worker_health::DEFAULT_REQUEST_TIMEOUT).unwrap();
        w.format_items(APA, LOCALE, &one, "citation", "text")
            .unwrap();
        println!(
            "first APA citation (spawn from source + engine build): {:.0} ms",
            ms(t)
        );
        let mut warm = Vec::new();
        for _ in 0..20 {
            let t = Instant::now();
            w.format_items(APA, LOCALE, &three, "both", "text").unwrap();
            warm.push(ms(t));
        }
        warm.sort_by(f64::total_cmp);
        println!(
            "warm 3-item APA: median {:.1} ms, max {:.1} ms",
            warm[10], warm[19]
        );
        let mut big = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            w.format_items(APA, LOCALE, &fifty, "bibliography", "text")
                .unwrap();
            big.push(ms(t));
        }
        big.sort_by(f64::total_cmp);
        println!(
            "50-item APA bibliography: median {:.0} ms, max {:.0} ms",
            big[2], big[4]
        );
    }
}
