//! Persistent warm QuickJS-NG (`rquickjs` 0.15) background worker running `citeproc-js`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::collation::{self, QUICKJS_INTL_SHIM_JS};
use crate::js_bytecode;
use crate::worker_health::{
    self, EngineFailure, ThreadAlive, WorkerHealth, is_out_of_memory as is_oom_error,
};
use crate::citeproc_js::{
    CITEPROC_HELPERS_JS, CITEPROC_WRAP_HEAD_JS, CITEPROC_WRAP_TAIL_JS, JsFormatOutput,
};
use anyhow::{Context as _, Result, anyhow};
use rquickjs::allocator::{Allocator, RustAllocator};
use rquickjs::module::{WriteOptions, WriteOptionsEndianness};
use rquickjs::{CatchResultExt, Context, Function, Module, Runtime, context::EvalOptions};

const WORKER_THREAD_STACK_BYTES: usize = 16 * 1024 * 1024;
const QJS_MAX_STACK_BYTES: usize = 8 * 1024 * 1024;
/// Heap limit for the citeproc worker. Measured: one cached APA `CSL.Engine` is ~150 MB live and a
/// 50-item document adds tens of MB of reference-cycle garbage per request, so 256 MB failed on
/// the second call ("out of memory in regexp execution"). `relieve_memory` collects once garbage
/// builds up; the limit leaves headroom for a few cached styles plus one very long document.
const QJS_MEMORY_LIMIT_BYTES: usize = 1024 * 1024 * 1024;

/// When the worker collects garbage and drops its cached engines (see [`relieve_memory`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct MemoryPolicy {
    /// Collect once the heap has grown this much past the size left by the previous collection.
    pub gc_garbage_trigger: i64,
    /// After a collection, drop the cached engines if the heap is still above this.
    pub evict_engines_above: i64,
}

impl Default for MemoryPolicy {
    /// In [`HeapMeter`] bytes, which run ~1.3x QuickJS's `memory_used_size` estimate (measured:
    /// one APA engine is ~150 MB by that estimate, ~195 MB by the meter): the same three cached
    /// APA engines fit before eviction as when these were 128 / 512 MB of `memory_used_size`.
    fn default() -> Self {
        Self {
            gc_garbage_trigger: 160 * 1024 * 1024,
            evict_engines_above: 640 * 1024 * 1024,
        }
    }
}

/// Bytes the worker's QuickJS runtime currently holds from its allocator, kept up to date by
/// [`CountingAllocator`]. Reading it is one atomic load, where `Runtime::memory_usage` walks the
/// whole heap (~250 ms at 300 MB), so the worker checks it after every request. It counts what
/// the runtime's 1 GiB limit counts (QuickJS's own `malloc_size`), plus its small-block arenas'
/// unused space.
#[derive(Clone, Default)]
pub(crate) struct HeapMeter(Arc<AtomicUsize>);

impl HeapMeter {
    pub fn bytes(&self) -> i64 {
        self.0.load(Ordering::Relaxed) as i64
    }
}

/// Rust's global allocator (via rquickjs' `RustAllocator`) plus a running byte count.
struct CountingAllocator(HeapMeter);

// SAFETY: every call is forwarded to `RustAllocator`, which upholds the `Allocator` contract;
// the wrapper only reads sizes of blocks that allocator returned.
unsafe impl Allocator for CountingAllocator {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        let p = RustAllocator.alloc(size);
        if !p.is_null() {
            // SAFETY: `p` was just returned by `RustAllocator`.
            self.0.0.fetch_add(unsafe { RustAllocator::usable_size(p) }, Ordering::Relaxed);
        }
        p
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        let p = RustAllocator.calloc(count, size);
        if !p.is_null() {
            // SAFETY: `p` was just returned by `RustAllocator`.
            self.0.0.fetch_add(unsafe { RustAllocator::usable_size(p) }, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        // SAFETY: the caller passes a live block from this allocator.
        unsafe {
            self.0.0.fetch_sub(RustAllocator::usable_size(ptr), Ordering::Relaxed);
            RustAllocator.dealloc(ptr);
        }
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        // SAFETY: the caller passes a live block from this allocator.
        unsafe {
            let old = RustAllocator::usable_size(ptr);
            let p = RustAllocator.realloc(ptr, new_size);
            if !p.is_null() {
                // On failure the old block is untouched and stays counted.
                self.0.0.fetch_sub(old, Ordering::Relaxed);
                self.0.0.fetch_add(RustAllocator::usable_size(p), Ordering::Relaxed);
            }
            p
        }
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        // SAFETY: forwarded contract.
        unsafe { RustAllocator::usable_size(ptr) }
    }
}

/// The worker's heap bookkeeping: the byte meter, the size left by the last collection, and the
/// policy. Shared by plain format requests and document sessions (`cite_session_qjs`).
pub(crate) struct Heap {
    meter: HeapMeter,
    baseline: i64,
    policy: MemoryPolicy,
    health: Arc<WorkerHealth>,
}

impl Heap {
    /// `true` once if the running request was stopped by its time limit (see
    /// [`WorkerHealth::take_timeout`]).
    pub fn take_timeout(&self) -> bool {
        self.health.take_timeout()
    }

    /// The request time limit.
    pub fn timeout(&self) -> Duration {
        self.health.timeout()
    }

    /// Bytes held by the runtime right now (one atomic load).
    pub fn used(&self) -> i64 {
        self.meter.bytes()
    }

    /// Run a full collection and remember the size it leaves.
    pub fn collect(&mut self, rt: &Runtime) {
        rt.run_gc();
        self.baseline = self.used();
    }
}

type WorkerJob = Box<dyn FnOnce(&Runtime, &Context, &mut Heap) + Send>;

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
    /// Run a closure on the worker thread with its runtime, context and heap bookkeeping
    /// (document citation sessions, `cite_session_qjs`). The closure sends its own reply.
    Run(WorkerJob),
    Shutdown,
}

/// One small item formatted by [`CiteprocWorker::prewarm`]: building the engine is most of the
/// cost, and the first cluster / bibliography pass warms the rest.
const PREWARM_ITEMS_JSON: &str = r#"[{"id":"zn-prewarm","type":"article-journal","title":"Warm-up","author":[{"family":"Zinc","given":"A"}],"container-title":"Journal","issued":{"date-parts":[[2024]]}}]"#;

/// Handle to a persistent warm QuickJS-NG thread hosting `citeproc-js` + an LRU cache of
/// compiled `CSL.Engine` instances (cap 8).
pub(crate) struct CiteprocWorker {
    tx: Mutex<Sender<WorkerRequest>>,
    health: Arc<WorkerHealth>,
    #[allow(dead_code)] // read by tests
    from_cache: bool,
}

impl CiteprocWorker {
    /// Spawn the persistent QuickJS-NG worker thread, loading `citeproc_commonjs.js` once.
    /// Each request may run for `timeout` before it is stopped.
    pub fn spawn(citeproc_js_path: &Path, timeout: Duration) -> Result<Self> {
        Self::spawn_with_limits(
            citeproc_js_path,
            Some(js_bytecode::shipped_path(citeproc_js_path)),
            js_bytecode::cache_dir(),
            MemoryPolicy::default(),
            timeout,
        )
    }

    /// Spawn with only the cache folder (no shipped bytecode); used by tests.
    #[cfg(test)]
    pub fn spawn_with_cache(citeproc_js_path: &Path, cache_dir: Option<PathBuf>) -> Result<Self> {
        Self::spawn_with_bytecode(citeproc_js_path, None, cache_dir)
    }

    /// Spawn with an explicit shipped-bytecode path and cache folder (`None` disables each).
    #[cfg(test)]
    pub fn spawn_with_bytecode(
        citeproc_js_path: &Path,
        shipped: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        Self::spawn_with_policy(citeproc_js_path, shipped, cache_dir, MemoryPolicy::default())
    }

    /// Spawn with an explicit [`MemoryPolicy`] (tests use tiny thresholds).
    #[cfg(test)]
    pub(crate) fn spawn_with_policy(
        citeproc_js_path: &Path,
        shipped: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        policy: MemoryPolicy,
    ) -> Result<Self> {
        Self::spawn_with_limits(
            citeproc_js_path,
            shipped,
            cache_dir,
            policy,
            worker_health::DEFAULT_REQUEST_TIMEOUT,
        )
    }

    /// Spawn with an explicit [`MemoryPolicy`] and per-request time limit.
    pub(crate) fn spawn_with_limits(
        citeproc_js_path: &Path,
        shipped: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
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
        let (init_tx, init_rx) = mpsc::channel::<Result<bool>>();
        let health = WorkerHealth::new(timeout);
        let thread_health = Arc::clone(&health);

        thread::Builder::new()
            .name("zn-citeproc-qjs".to_owned())
            .stack_size(WORKER_THREAD_STACK_BYTES)
            .spawn(move || {
                // Dropped last: marks the worker dead however the thread ends.
                let _alive = ThreadAlive(Arc::clone(&thread_health));
                let runtime_init = init_quickjs_context(
                    &citeproc_source,
                    shipped.as_deref(),
                    cache_dir.as_deref(),
                );
                let (rt, ctx, meter, from_cache) = match runtime_init {
                    Ok(started) => started,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };
                // Stops a request that runs past the time limit (uncatchable by the script).
                let watch = Arc::clone(&thread_health);
                rt.set_interrupt_handler(Some(Box::new(move || watch.check_deadline())));
                let _ = init_tx.send(Ok(from_cache));
                let baseline = meter.bytes();
                let mut heap = Heap {
                    meter,
                    baseline,
                    policy,
                    health: Arc::clone(&thread_health),
                };
                while let Ok(req) = rx.recv() {
                    if matches!(req, WorkerRequest::Shutdown) {
                        break;
                    }
                    thread_health.begin();
                    // A panic fails only this request (its reply channel is dropped, so the
                    // caller gets an error); the worker keeps serving.
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        serve(req, &rt, &ctx, &mut heap)
                    }));
                    let stopped = thread_health.end();
                    if let Err(payload) = &outcome {
                        log::error!(
                            "citeproc-js request failed unexpectedly: {}",
                            worker_health::panic_message(payload.as_ref())
                        );
                    }
                    if stopped || outcome.is_err() {
                        // The script was cut off mid-run: its cached engine may be half-updated.
                        clear_engine_cache(&ctx);
                    }
                }
            })
            .context("failed to spawn zn-citeproc-qjs worker thread")?;

        let from_cache = init_rx
            .recv()
            .map_err(|_| anyhow!("zn-citeproc-qjs worker thread exited during startup"))??;

        Ok(Self {
            tx: Mutex::new(tx),
            health,
            from_cache,
        })
    }

    /// `true` when this worker started from the precompiled bytecode cache.
    #[cfg(test)]
    pub fn loaded_from_cache(&self) -> bool {
        self.from_cache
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
        self.tx.lock().unwrap().send(WorkerRequest::EngineBuilds(reply_tx)).unwrap();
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
}

impl CiteprocWorker {
    /// Run `f` on the worker thread (which owns the QuickJS runtime) and wait for its result.
    pub(crate) fn run<R, F>(&self, f: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&Runtime, &Context, &mut Heap) -> R + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::channel();
        {
            let guard = self
                .tx
                .lock()
                .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?;
            guard
                .send(WorkerRequest::Run(Box::new(move |rt, ctx, heap| {
                    let _ = reply_tx.send(f(rt, ctx, heap));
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

/// Compile a JavaScript bundle (such as `citeproc_commonjs.js`) into QuickJS-NG serialized
/// module bytecode (little-endian) via `rquickjs::Module::declare` + `Module::write`.
pub fn compile_bytecode_cache(js_source: &str) -> Result<Vec<u8>> {
    let rt = Runtime::new().map_err(|e| anyhow!("QuickJS Runtime::new failed: {e}"))?;
    rt.set_max_stack_size(QJS_MAX_STACK_BYTES);
    rt.set_memory_limit(QJS_MEMORY_LIMIT_BYTES);
    let ctx = Context::full(&rt).map_err(|e| anyhow!("QuickJS Context::full failed: {e}"))?;

    let wrapped = format!(
        "const module = {{ exports: {{}} }};\n\
         const exports = module.exports;\n\
         var DOMParser;\n\
         {js_source}\n\
         export const CSL = module.exports;\n\
         export default module.exports;\n"
    );

    ctx.with(|ctx| {
        let module = Module::declare(ctx.clone(), "citeproc_commonjs.js", wrapped)
            .catch(&ctx)
            .map_err(|e| anyhow!("QuickJS Module::declare failed: {e}"))?;
        let bytes = module
            .write(WriteOptions {
                endianness: WriteOptionsEndianness::Little,
                ..WriteOptions::default()
            })
            .catch(&ctx)
            .map_err(|e| anyhow!("QuickJS Module::write failed: {e}"))?;
        Ok(bytes)
    })
}

/// Source of the single script that defines `CSL` and installs the shared helpers (what the
/// bytecode contains; equivalent to the two source evaluations in `init_quickjs_context`).
fn combined_script(citeproc_source: &str) -> String {
    format!("{CITEPROC_WRAP_HEAD_JS}{citeproc_source}{CITEPROC_WRAP_TAIL_JS}\n{CITEPROC_HELPERS_JS}")
}

fn bytecode_key(citeproc_source: &str) -> String {
    js_bytecode::cache_key(&[
        citeproc_source.as_bytes(),
        CITEPROC_WRAP_HEAD_JS.as_bytes(),
        CITEPROC_WRAP_TAIL_JS.as_bytes(),
        CITEPROC_HELPERS_JS.as_bytes(),
        // Not part of the bytecode (it runs first, on every start), but citeproc-js behaves
        // differently with it, so a change to it must not reuse old cache files.
        QUICKJS_INTL_SHIM_JS.as_bytes(),
    ])
}

fn compile_citeproc_script(citeproc_source: &str) -> Result<Vec<u8>> {
    js_bytecode::compile_global_script(&combined_script(citeproc_source), "citeproc_web_bundle.js")
}

/// Packaging entry point: compile `citeproc_js_path` (plus the shared glue) and write keyed
/// bytecode to `out`. Returns the payload size. Verifies the file loads before returning.
pub fn compile_citeproc_bytecode_file(citeproc_js_path: &Path, out: &Path) -> Result<usize> {
    let source = fs::read_to_string(citeproc_js_path)
        .with_context(|| format!("failed to read {}", citeproc_js_path.display()))?;
    let bytes = compile_citeproc_script(&source)?;
    let key = bytecode_key(&source);
    js_bytecode::write_file_atomic(out, &key, &bytes)
        .with_context(|| format!("failed to write {}", out.display()))?;
    let (_rt, ctx, _meter) = new_context()?;
    let payload = js_bytecode::read_valid(out, &key)
        .ok_or_else(|| anyhow!("written bytecode failed validation"))?;
    load_bytecode(&ctx, &payload)?;
    Ok(payload.len())
}

fn new_context() -> Result<(Runtime, Context, HeapMeter)> {
    let meter = HeapMeter::default();
    let rt = Runtime::new_with_alloc(CountingAllocator(meter.clone()))
        .map_err(|e| anyhow!("QuickJS Runtime::new failed: {e}"))?;
    rt.set_max_stack_size(QJS_MAX_STACK_BYTES);
    rt.set_memory_limit(QJS_MEMORY_LIMIT_BYTES);
    let ctx = Context::full(&rt).map_err(|e| anyhow!("QuickJS Context::full failed: {e}"))?;
    Ok((rt, ctx, meter))
}

/// Evaluate bytecode (defines `globalThis.CSL` and the `__zn*` helpers) and sanity-check it.
fn load_bytecode(ctx: &Context, bytes: &[u8]) -> Result<()> {
    ctx.with(|ctx| {
        js_bytecode::eval_global_bytecode(&ctx, bytes)?;
        let ok: bool = ctx
            .eval(
                "typeof globalThis.__znFormatItems === 'function' && typeof globalThis.__znFormatDocument === 'function'",
            )
            .catch(&ctx)
            .map_err(|e| anyhow!("bytecode sanity check failed: {e}"))?;
        if ok {
            Ok(())
        } else {
            Err(anyhow!("bytecode did not install the citeproc helpers"))
        }
    })
}

fn init_quickjs_context(
    citeproc_source: &str,
    shipped: Option<&Path>,
    cache_dir: Option<&Path>,
) -> Result<(Runtime, Context, HeapMeter, bool)> {
    let (rt, ctx, meter) = new_context()?;

    ctx.with(|ctx| {
        let mut opts = EvalOptions::default();
        opts.global = true;
        opts.strict = false;

        // 1. Minimal console / dump shims so citeproc-js warnings never throw ReferenceError.
        ctx.eval_with_options::<(), _>(
            r#"
            if (typeof globalThis.console === "undefined") {
                globalThis.console = { log() {}, warn() {}, error() {}, debug() {} };
            }
            if (typeof globalThis.dump === "undefined") {
                globalThis.dump = function() {};
            }
            "#,
            opts,
        )
        .catch(&ctx)
        .map_err(|e| anyhow!("QuickJS shim init failed: {e}"))?;

        // Unicode collation (ICU4X) behind localeCompare / Intl.Collator, so citeproc-js sorts
        // bibliographies as Zotero does.
        collation::install(&ctx)
            .catch(&ctx)
            .map_err(|e| anyhow!("installing the collation shim failed: {e}"))?;
        Ok::<(), anyhow::Error>(())
    })?;

    // 2. Fast path: precompiled bytecode, shipped next to citeproc_commonjs.js first, then the
    //    app cache folder. Each candidate must carry the matching key; any failure moves on.
    let key = bytecode_key(citeproc_source);
    let cache_file = cache_dir.map(|d| d.join(format!("citeproc-{key}.qbc")));
    for path in shipped.iter().map(|p| p.to_path_buf()).chain(cache_file.clone()) {
        let loaded = js_bytecode::read_valid(&path, &key)
            .ok_or_else(|| anyhow!("no valid bytecode file"))
            .and_then(|bytes| load_bytecode(&ctx, &bytes));
        match loaded {
            Ok(()) => {
                log::debug!("citeproc-js loaded from bytecode {}", path.display());
                return Ok((rt, ctx, meter, true));
            }
            Err(err) => log::debug!("citeproc-js bytecode {} not used: {err}", path.display()),
        }
    }

    // 3. Source path (also the fallback). A failed bytecode load may have half-run the bundle,
    //    so everything below simply redefines `CSL` and the helpers.
    ctx.with(|ctx| {
        let mut cjs_opts = EvalOptions::default();
        cjs_opts.global = true;
        cjs_opts.strict = false;

        let loader_script =
            format!("{CITEPROC_WRAP_HEAD_JS}{citeproc_source}{CITEPROC_WRAP_TAIL_JS}");
        ctx.eval_with_options::<(), _>(loader_script, cjs_opts)
            .catch(&ctx)
            .map_err(|e| anyhow!("loading citeproc_commonjs.js failed: {e}"))?;

        // 4. Install LRU engine cache (cap 8) + formatting helpers.
        let mut helper_opts = EvalOptions::default();
        helper_opts.global = true;
        helper_opts.strict = true;

        ctx.eval_with_options::<(), _>(CITEPROC_HELPERS_JS, helper_opts)
            .catch(&ctx)
            .map_err(|e| anyhow!("installing __znFormatItems helpers failed: {e}"))?;

        Ok::<(), anyhow::Error>(())
    })?;

    // 5. Write the cache off the worker thread so the first citation is not delayed. Old
    //    `citeproc-*.qbc` files for other keys are removed.
    if let (Some(dir), Some(file)) = (cache_dir.map(Path::to_path_buf), cache_file) {
        let source = citeproc_source.to_owned();
        let _ = thread::Builder::new()
            .name("zn-citeproc-bytecode".to_owned())
            .stack_size(WORKER_THREAD_STACK_BYTES)
            .spawn(move || {
                let res = compile_citeproc_script(&source).and_then(|bytes| {
                    js_bytecode::write_file_atomic(&file, &bytecode_key(&source), &bytes)
                        .map_err(Into::into)
                });
                match res {
                    Ok(()) => {
                        if let Ok(entries) = fs::read_dir(&dir) {
                            for entry in entries.flatten() {
                                let name = entry.file_name().to_string_lossy().into_owned();
                                if name.starts_with("citeproc-")
                                    && name.ends_with(".qbc")
                                    && entry.path() != file
                                {
                                    let _ = fs::remove_file(entry.path());
                                }
                            }
                        }
                    }
                    Err(err) => log::debug!("could not write citeproc-js bytecode cache: {err}"),
                }
            });
    }

    Ok((rt, ctx, meter, false))
}

/// Handle one request on the worker thread (`Shutdown` is handled by the loop).
fn serve(req: WorkerRequest, rt: &Runtime, ctx: &Context, heap: &mut Heap) {
    match req {
        WorkerRequest::FormatItems {
            style_xml,
            locale_xml,
            items_json,
            mode,
            output_format,
            reply,
        } => {
            let res = format_with_retry(rt, ctx, heap, || {
                call_zn_format_items(
                    ctx,
                    style_xml.clone(),
                    locale_xml.clone(),
                    items_json.clone(),
                    mode.clone(),
                    output_format.clone(),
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
            let res = format_with_retry(rt, ctx, heap, || {
                call_zn_format_document(
                    ctx,
                    style_xml.clone(),
                    locale_xml.clone(),
                    items_json.clone(),
                    clusters_json.clone(),
                    output_format.clone(),
                )
            });
            let _ = reply.send(res);
        }
        #[cfg(test)]
        WorkerRequest::EngineBuilds(reply) => {
            let n = ctx.with(|ctx| {
                ctx.eval::<f64, _>("globalThis.__znEngineBuilds()").unwrap_or(-1.0)
            });
            let _ = reply.send(n as u64);
        }
        WorkerRequest::Run(job) => {
            // The job handles its own out-of-memory retry and session budget; the shared
            // collection / eviction runs after it.
            job(rt, ctx, heap);
            relieve_memory(rt, ctx, heap, false);
        }
        WorkerRequest::Shutdown => {}
    }
}

/// Run a format call; on out of memory drop cached engines, collect and retry once. A call
/// stopped by the time limit fails with [`EngineFailure::timed_out`] (not retried).
fn format_with_retry(
    rt: &Runtime,
    ctx: &Context,
    heap: &mut Heap,
    call: impl Fn() -> Result<JsFormatOutput>,
) -> Result<JsFormatOutput> {
    let mut res = call();
    if heap.take_timeout() {
        return Err(EngineFailure::timed_out(heap.timeout()));
    }
    if is_out_of_memory(&res) {
        // Heap exhausted: drop cached engines, collect, retry once.
        relieve_memory(rt, ctx, heap, true);
        res = call();
        if heap.take_timeout() {
            return Err(EngineFailure::timed_out(heap.timeout()));
        }
    }
    relieve_memory(rt, ctx, heap, false);
    res
}

/// Drop cached `CSL.Engine`s (document sessions stay).
pub(crate) fn clear_engine_cache(ctx: &Context) {
    ctx.with(|ctx| {
        let _ = ctx.eval::<(), _>(
            "globalThis.__znClearEngineCache && globalThis.__znClearEngineCache()",
        );
    });
}

fn is_out_of_memory(res: &Result<JsFormatOutput>) -> bool {
    matches!(res, Err(e) if is_oom_error(e))
}

/// Keep the QuickJS heap healthy between requests; runs after every request (the check is one
/// atomic load, see [`HeapMeter`]). One cached `CSL.Engine` (style + locale) is ~150 MB live and
/// every request leaves reference-cycle garbage behind, so once the heap has grown
/// `gc_garbage_trigger` past the size left by the previous collection we collect (~0.3 s, so not
/// after every request). If the heap is still above `evict_engines_above` (many styles cached)
/// the cached engines are dropped too. `force_evict` is the out-of-memory retry path.
fn relieve_memory(rt: &Runtime, ctx: &Context, heap: &mut Heap, force_evict: bool) {
    let before = heap.used();
    if !force_evict && before < heap.baseline + heap.policy.gc_garbage_trigger {
        return;
    }
    heap.collect(rt);
    if force_evict || heap.used() > heap.policy.evict_engines_above {
        ctx.with(|ctx| {
            let _ = ctx.eval::<(), _>("globalThis.__znClearEngines && globalThis.__znClearEngines()");
        });
        heap.collect(rt);
    }
    log::debug!("citeproc heap: {before} -> {} bytes (evict={force_evict})", heap.used());
}

fn call_zn_format_items(
    ctx: &Context,
    style_xml: String,
    locale_xml: String,
    items_json: String,
    mode: String,
    output_format: String,
) -> Result<JsFormatOutput> {
    ctx.with(|ctx| {
        let func: Function = ctx
            .globals()
            .get("__znFormatItems")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing global __znFormatItems: {e}"))?;
        let raw_json: String = func
            .call((style_xml, locale_xml, items_json, mode, output_format))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znFormatItems threw JS error: {e}"))?;
        serde_json::from_str(&raw_json)
            .with_context(|| format!("failed to parse __znFormatItems JSON output: {raw_json}"))
    })
}

fn call_zn_format_document(
    ctx: &Context,
    style_xml: String,
    locale_xml: String,
    items_json: String,
    clusters_json: String,
    output_format: String,
) -> Result<JsFormatOutput> {
    ctx.with(|ctx| {
        let func: Function = ctx
            .globals()
            .get("__znFormatDocument")
            .catch(&ctx)
            .map_err(|e| anyhow!("missing global __znFormatDocument: {e}"))?;
        let raw_json: String = func
            .call((
                style_xml,
                locale_xml,
                items_json,
                clusters_json,
                output_format,
            ))
            .catch(&ctx)
            .map_err(|e| anyhow!("__znFormatDocument threw JS error: {e}"))?;
        serde_json::from_str(&raw_json)
            .with_context(|| format!("failed to parse __znFormatDocument JSON output: {raw_json}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const GOLDEN: &str = include_str!("../js/citeproc_golden.json");
    const APA: &str = include_str!("../tests/fixtures/apa.csl");
    const VANCOUVER: &str = include_str!("../tests/fixtures/vancouver.csl");
    const LOCALE: &str = include_str!("../tests/fixtures/locales-en-US.xml");

    fn require_citeproc_path() -> Option<PathBuf> {
        crate::require_citeproc_path()
    }

    fn temp_cache(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zn-citeproc-cache-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn key_for(path: &Path) -> String {
        bytecode_key(&fs::read_to_string(path).unwrap())
    }

    fn wait_for_cache(dir: &Path, key: &str) -> Vec<u8> {
        let file = dir.join(format!("citeproc-{key}.qbc"));
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if let Some(payload) = js_bytecode::read_valid(&file, key) {
                return payload;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("bytecode cache file was not written: {}", file.display());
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
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("golden");
        let first = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        assert!(!first.loaded_from_cache());
        assert_matches_golden(&first);
        wait_for_cache(&dir, &key_for(&path));
        let second = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        assert!(
            second.loaded_from_cache(),
            "second start should use bytecode"
        );
        assert_matches_golden(&second);
        let nocache = CiteprocWorker::spawn_with_cache(&path, None).unwrap();
        assert!(!nocache.loaded_from_cache());
        assert_matches_golden(&nocache);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_cache_falls_back_and_is_rewritten() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("corrupt");
        let key = key_for(&path);
        drop(CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap());
        let good = wait_for_cache(&dir, &key);
        let file = dir.join(format!("citeproc-{key}.qbc"));

        // Flip payload bytes: checksum no longer matches.
        let mut bytes = fs::read(&file).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        bytes[100] ^= 0xff;
        fs::write(&file, &bytes).unwrap();
        let w = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        assert!(!w.loaded_from_cache());
        assert_matches_golden(&w);
        assert_eq!(wait_for_cache(&dir, &key), good, "cache must be rewritten");

        // Valid header and checksum but garbage bytecode: QuickJS rejects it, source is used.
        let garbage = vec![0xabu8; 4096];
        js_bytecode::write_file_atomic(&file, &key, &garbage).unwrap();
        let w = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        assert!(!w.loaded_from_cache());
        assert_matches_golden(&w);
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && wait_payload(&file, &key) == Some(garbage.clone()) {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            wait_payload(&file, &key),
            Some(good),
            "garbage cache rewritten"
        );

        // Truncated file.
        fs::write(&file, b"ZNQJSBC1").unwrap();
        let w = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        assert!(!w.loaded_from_cache());
        assert_matches_golden(&w);
        let _ = fs::remove_dir_all(&dir);
    }

    fn wait_payload(file: &Path, key: &str) -> Option<Vec<u8>> {
        js_bytecode::read_valid(file, key)
    }

    #[test]
    fn mismatched_key_is_ignored() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("key");
        let key = key_for(&path);
        drop(CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap());
        let good = wait_for_cache(&dir, &key);
        let file = dir.join(format!("citeproc-{key}.qbc"));

        // A cache made for different citeproc source (other key) sitting at this key's path.
        let mut bytes = fs::read(&file).unwrap();
        bytes[8..24].copy_from_slice(b"0123456789abcdef");
        fs::write(&file, &bytes).unwrap();
        assert!(js_bytecode::read_valid(&file, &key).is_none());
        let w = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        assert!(!w.loaded_from_cache());
        assert_eq!(wait_for_cache(&dir, &key), good);

        // Different source text means a different key.
        assert_ne!(
            js_bytecode::cache_key(&[b"a"]),
            js_bytecode::cache_key(&[b"b"])
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compile_mode_writes_loadable_shipped_bytecode_that_is_used() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("shipped");
        fs::create_dir_all(&dir).unwrap();
        let qbc = js_bytecode::shipped_path(&dir.join("citeproc_commonjs.js"));
        let n = compile_citeproc_bytecode_file(&path, &qbc).unwrap();
        assert!(n > 100_000, "bytecode unexpectedly small: {n}");
        assert!(js_bytecode::read_valid(&qbc, &key_for(&path)).is_some());

        // Shipped file is used, with no cache folder at all.
        let w = CiteprocWorker::spawn_with_bytecode(&path, Some(qbc.clone()), None).unwrap();
        assert!(w.loaded_from_cache());
        assert_matches_golden(&w);

        // Corrupt shipped file: falls back to the cache folder / source, never fails.
        let good = fs::read(&qbc).unwrap();
        let mut bad = good.clone();
        bad[60] ^= 0xff;
        fs::write(&qbc, &bad).unwrap();
        let cache = dir.join("cache");
        let w = CiteprocWorker::spawn_with_bytecode(&path, Some(qbc.clone()), Some(cache.clone()))
            .unwrap();
        assert!(!w.loaded_from_cache());
        assert_matches_golden(&w);
        wait_for_cache(&cache, &key_for(&path));

        // Next start: shipped still bad, cache folder is used.
        let w = CiteprocWorker::spawn_with_bytecode(&path, Some(qbc.clone()), Some(cache.clone()))
            .unwrap();
        assert!(w.loaded_from_cache());

        // Shipped file built for different citeproc source (key mismatch) is ignored.
        let mut other = good;
        other[8..24].copy_from_slice(b"fedcba9876543210");
        fs::write(&qbc, &other).unwrap();
        let w = CiteprocWorker::spawn_with_bytecode(&path, Some(qbc), None).unwrap();
        assert!(!w.loaded_from_cache());
        assert_matches_golden(&w);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Bibliography and citation sort order must match citeproc-js on a real ICU engine (oracle
    /// recorded by `js/citeproc_collation.test.ts` under Bun), from source and from bytecode.
    #[test]
    fn collation_matches_icu_oracle() {
        let Some(path) = require_citeproc_path() else { return };
        let golden: serde_json::Value =
            serde_json::from_str(include_str!("../js/citeproc_collation_golden.json")).unwrap();
        let items = golden["items"].to_string();
        let expected = &golden["expected"];
        let dir = temp_cache("collation");
        let source = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        wait_for_cache(&dir, &key_for(&path));
        let cached = CiteprocWorker::spawn_with_cache(&path, Some(dir.clone())).unwrap();
        assert!(cached.loaded_from_cache());
        for worker in [&source, &cached] {
            let got = worker.format_items(APA, LOCALE, &items, "both", "text").unwrap();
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
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prewarm_builds_the_engine_once_and_leaves_output_unchanged() {
        let Some(path) = require_citeproc_path() else { return };
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();
        let w = CiteprocWorker::spawn_with_cache(&path, None).unwrap();
        assert_eq!(w.engine_builds(), 0);
        w.prewarm(APA, LOCALE).unwrap();
        w.prewarm(APA, LOCALE).unwrap();
        assert_eq!(w.engine_builds(), 1, "prewarm builds the engine; a second prewarm reuses it");
        let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        assert_eq!(w.engine_builds(), 1, "format after prewarm must not rebuild the engine");
        let exp = &golden["expected"]["apa/text/items"];
        assert_eq!(got.citations, serde_json::from_value::<Vec<String>>(exp["citations"].clone()).unwrap());
        assert_eq!(got.bibliography, exp["bibliography"].as_str().unwrap());
        // The warm-up item leaves no trace in any later output.
        assert_matches_golden(&w);
        assert_eq!(w.engine_builds(), 2, "only vancouver is new");
    }

    const IEEE: &str = include_str!("../tests/fixtures/ieee.csl");
    const CHICAGO_NOTE: &str = include_str!("../tests/fixtures/chicago-note.csl");

    fn all_outputs(w: &CiteprocWorker, items: &str, clusters: &str) -> Vec<(String, Vec<String>, String)> {
        let mut out = Vec::new();
        for (name, xml) in [("apa", APA), ("vancouver", VANCOUVER), ("ieee", IEEE), ("chicago-note", CHICAGO_NOTE)] {
            for fmt in ["text", "html"] {
                let a = w.format_items(xml, LOCALE, items, "both", fmt).unwrap();
                out.push((format!("{name}/{fmt}/items"), a.citations, a.bibliography));
                let d = w.format_document(xml, LOCALE, items, clusters, fmt).unwrap();
                out.push((format!("{name}/{fmt}/document"), d.citations, d.bibliography));
            }
        }
        out
    }

    fn eval_on_worker(w: &CiteprocWorker, js: &'static str) -> bool {
        w.run(move |_, ctx, _| ctx.with(|ctx| ctx.eval::<bool, _>(js).unwrap())).unwrap()
    }

    /// The macro index in `citeproc_helpers.js` changes speed only: every style formats exactly
    /// as with citeproc-js's own tree walk, from source and from bytecode.
    fn assert_macro_index_leaves_output_identical(use_bytecode: bool) {
        let Some(path) = require_citeproc_path() else { return };
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let mut items: Vec<serde_json::Value> = golden["items"].as_array().unwrap().clone();
        items.extend(serde_json::from_str::<Vec<serde_json::Value>>(&synthetic_items(8)).unwrap());
        let ids: Vec<String> = items.iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
        let clusters = serde_json::json!([
            [ids[0]], [ids[1], ids[0]], [ids[0]], [ids[2], ids[3], ids[4]], [ids[2]],
            [ids[5]], [ids[6], ids[7]], [ids[1]], [ids[8], ids[9]], [ids[9]],
        ]);
        let (items, clusters) = (serde_json::to_string(&items).unwrap(), clusters.to_string());

        let (dir, shipped) = if use_bytecode {
            let dir = temp_cache("macro-index");
            fs::create_dir_all(&dir).unwrap();
            let qbc = dir.join("citeproc_commonjs.qbc");
            compile_citeproc_bytecode_file(&path, &qbc).unwrap();
            (Some(dir), Some(qbc))
        } else {
            (None, None)
        };

        // This checks output, not speed: the unindexed tree walk on a busy CI machine can take
        // longer than the app's per-request limit, so allow more time per call here.
        let w = CiteprocWorker::spawn_with_limits(
            &path,
            shipped.clone(),
            None,
            MemoryPolicy::default(),
            Duration::from_secs(300),
        )
        .unwrap();
        assert_eq!(w.loaded_from_cache(), shipped.is_some());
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
            assert!(!a.1.is_empty() && !a.2.is_empty(), "{} formatted nothing", a.0);
        }
        if let Some(dir) = dir {
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn macro_index_leaves_output_identical_from_source() {
        assert_macro_index_leaves_output_identical(false);
    }

    #[test]
    fn macro_index_leaves_output_identical_from_bytecode() {
        assert_macro_index_leaves_output_identical(true);
    }

    /// The counting allocator tracks what QuickJS itself counts against the memory limit.
    #[test]
    fn heap_meter_tracks_quickjs_malloc_size() {
        let Some(path) = require_citeproc_path() else { return };
        let w = CiteprocWorker::spawn_with_cache(&path, None).unwrap();
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();
        let measure = || {
            w.run(|rt, _, heap| {
                let u = rt.memory_usage();
                (heap.used(), u.malloc_size, u.memory_used_size)
            })
            .unwrap()
        };
        let (empty, _, _) = measure();
        w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        let (used, malloc_size, memory_used) = measure();
        println!("meter {empty} -> {used} bytes; QuickJS malloc_size {malloc_size}, memory_used_size {memory_used}");
        assert!(used > empty + 50 * 1024 * 1024, "an APA engine is tens of MB: {empty} -> {used}");
        assert!(used >= malloc_size, "meter {used} < malloc_size {malloc_size}");
        assert!(used < malloc_size + malloc_size / 4, "meter {used} far above malloc_size {malloc_size}");
    }

    /// Collection and engine eviction still run, now driven by the cheap meter, after format
    /// requests and after session jobs alike.
    #[test]
    fn memory_policy_evicts_cached_engines() {
        let Some(path) = require_citeproc_path() else { return };
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();

        // Default policy: one APA engine stays cached across requests.
        let w = CiteprocWorker::spawn_with_cache(&path, None).unwrap();
        for _ in 0..3 {
            w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        }
        assert_eq!(w.engine_builds(), 1);

        // Any heap is "too big": every request collects and drops the cached engines.
        let tiny = MemoryPolicy { gc_garbage_trigger: 0, evict_engines_above: 0 };
        let w = CiteprocWorker::spawn_with_policy(&path, None, None, tiny).unwrap();
        let exp = &golden["expected"]["apa/text/items"];
        for n in 1..=3 {
            let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
            assert_eq!(got.bibliography, exp["bibliography"].as_str().unwrap());
            assert_eq!(w.engine_builds(), n, "engine evicted after each request");
        }
        let doc_clusters = golden["clusters"].to_string();
        w.format_document(APA, LOCALE, &items, &doc_clusters, "text").unwrap();
        assert_eq!(w.engine_builds(), 4);
        let before = w.run(|_, _, heap| heap.used()).unwrap();
        assert!(before < 100 * 1024 * 1024, "engines were freed: {before} bytes");

        // A job on the worker (as document sessions run) is followed by the same check.
        let js_items = items.clone();
        w.run(move |_, ctx, _| {
            ctx.with(|ctx| {
                let f: Function = ctx.globals().get("__znFormatItems").unwrap();
                let _: String = f
                    .call((APA, LOCALE, js_items, "both", "text"))
                    .unwrap();
            })
        })
        .unwrap();
        assert_eq!(w.engine_builds(), 5);
        w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        assert_eq!(w.engine_builds(), 6, "the job's engine was evicted after it");
    }

    /// Timing only: `cargo test -p zn-cite-runtime --lib cold_first_citation_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn cold_first_citation_timing() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("timing");
        fs::create_dir_all(&dir).unwrap();
        let qbc = dir.join("citeproc_commonjs.qbc");
        let t = Instant::now();
        let n = compile_citeproc_bytecode_file(&path, &qbc).unwrap();
        println!("precompile: {:.0} ms, {n} bytes", t.elapsed().as_secs_f64() * 1e3);
        let items = serde_json::to_string(&serde_json::from_str::<serde_json::Value>(GOLDEN).unwrap()["items"]).unwrap();
        for round in 0..1 {
            for (label, shipped) in [("source", None), ("bytecode", Some(qbc.clone()))] {
                let t = Instant::now();
                let w = CiteprocWorker::spawn_with_bytecode(&path, shipped, None).unwrap();
                let spawn = t.elapsed();
                w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
                let t2 = Instant::now();
                w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
                println!("  warm second call: {:.1} ms", t2.elapsed().as_secs_f64() * 1e3);
                println!(
                    "round {round} {label}: spawn {:.1} ms, first citation total {:.1} ms (from_cache={})",
                    spawn.as_secs_f64() * 1e3,
                    t.elapsed().as_secs_f64() * 1e3,
                    w.loaded_from_cache()
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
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
        let Some(path) = require_citeproc_path() else { return };
        let w = CiteprocWorker::spawn_with_cache(&path, None).unwrap();
        let items = golden_items();
        let want = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        for _ in 0..2 {
            let err = w
                .run(|_, _, _| -> u32 { panic!("boom (expected by this test)") })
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

    /// A request that never ends is stopped at the time limit; the next request works.
    #[test]
    fn runaway_request_is_stopped_and_next_request_works() {
        let Some(path) = require_citeproc_path() else { return };
        // Legitimate requests get a limit no machine reaches (the first APA citation builds the
        // engine: seconds in a loaded debug run, and again after each stop clears the cache);
        // the runaway ones a short limit.
        let generous = Duration::from_secs(120);
        let limit = Duration::from_secs(3);
        let w = CiteprocWorker::spawn_with_limits(&path, None, None, MemoryPolicy::default(), generous)
            .unwrap();
        let items = golden_items();
        let want = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        w.set_timeout_for_test(limit);

        // A script looping in a job, and a format call whose JS loops (in a regexp-free loop).
        let t = Instant::now();
        let (failed, timed_out) = w
            .run(|_, ctx, heap| {
                let failed = ctx.with(|ctx| ctx.eval::<(), _>("for (;;) {}").is_err());
                (failed, heap.take_timeout())
            })
            .unwrap();
        assert!(failed && timed_out);
        assert!(t.elapsed() < generous / 2, "{:?}", t.elapsed());

        assert!(eval_on_worker(
            &w,
            "globalThis.__saved = globalThis.__znFormatItems; \
             globalThis.__znFormatItems = function() { for (;;) {} }; true"
        ));
        let t = Instant::now();
        let err = w.format_items(APA, LOCALE, &items, "both", "text").unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(worker_health::FailureKind::TimedOut),
            "{err:#}"
        );
        assert!(t.elapsed() < generous / 2, "{:?}", t.elapsed());
        assert!(eval_on_worker(&w, "globalThis.__znFormatItems = globalThis.__saved; true"));
        w.set_timeout_for_test(generous);

        let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        assert_eq!(got.bibliography, want.bibliography);
        assert!(w.is_alive());
    }

    /// A worker whose thread exited answers every request with an error instead of hanging.
    #[test]
    fn stopped_worker_answers_with_an_error() {
        let Some(path) = require_citeproc_path() else { return };
        let w = CiteprocWorker::spawn_with_cache(&path, None).unwrap();
        w.shut_down_for_test();
        let err = w.format_items(APA, LOCALE, "[]", "both", "text").unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(worker_health::FailureKind::Stopped),
            "{err:#}"
        );
        assert!(w.run(|_, _, _| ()).is_err());
    }

    /// Timing only (`--release`): first APA citation from source (no bytecode), warm 3-item APA,
    /// 50-item APA bibliography.
    /// `cargo test --release -p zn-cite-runtime --lib apa_request_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn apa_request_timing() {
        let Some(path) = require_citeproc_path() else { return };
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let one = synthetic_items(1);
        let three = synthetic_items(3);
        let fifty = synthetic_items(50);
        let t = Instant::now();
        let w = CiteprocWorker::spawn_with_cache(&path, None).unwrap();
        w.format_items(APA, LOCALE, &one, "citation", "text").unwrap();
        println!("first APA citation (spawn from source + engine build): {:.0} ms", ms(t));
        let mut warm = Vec::new();
        for _ in 0..20 {
            let t = Instant::now();
            w.format_items(APA, LOCALE, &three, "both", "text").unwrap();
            warm.push(ms(t));
        }
        warm.sort_by(f64::total_cmp);
        println!("warm 3-item APA: median {:.1} ms, max {:.1} ms", warm[10], warm[19]);
        let mut big = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            w.format_items(APA, LOCALE, &fifty, "bibliography", "text").unwrap();
            big.push(ms(t));
        }
        big.sort_by(f64::total_cmp);
        println!("50-item APA bibliography: median {:.0} ms, max {:.0} ms", big[2], big[4]);
    }
}
