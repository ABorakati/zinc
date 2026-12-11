//! Persistent V8 (`v8` crate, rusty_v8) background worker running `citeproc-js` on desktop.
//!
//! Mirrors [`crate::quickjs_worker`]: one dedicated thread owns the isolate and serves
//! FormatItems / FormatDocument / Run requests in order, with the same JavaScript glue
//! (`citeproc_helpers.js`, `citeproc_session.js`) and its engine cache. V8 is linked without ICU
//! data, so the same ICU4X collation shim as QuickJS (`quickjs_intl_shim.js` + `collation.rs`)
//! provides `localeCompare` and `Intl.Collator`; output is identical on both engines.
//!
//! Startup: V8 compiles lazily, so evaluating citeproc-js from source takes ~20 ms; the cost of a
//! first citation is building the `CSL.Engine` (~0.6-0.8 s for APA). The isolate starts from a
//! V8 startup snapshot when one is available: a plain one (citeproc-js + glue) shipped next to
//! `citeproc_commonjs.js` (`*.v8snap`, written by `zinc-gpui --precompile-js`; saves only a few
//! ms), or, opt-in (`ZN_CITE_V8_WARM_SNAPSHOT`), one in the app cache folder with given styles'
//! engines already built (created on first start; first APA citation ~0.2 s instead of ~0.7 s,
//! but ~30 MB on disk and ~65 MB more RSS). A snapshot file is used only when its key matches
//! (sources, V8 version and flags, crate version, target) and its checksum is intact. V8 allows
//! one snapshot per process at a time; see [`Family`].
//!
//! Memory: the heap is capped ([`V8_HEAP_LIMIT_BYTES`]); when V8 nears the cap the running
//! script is terminated (near-heap-limit callback) and the request fails with "out of memory",
//! which the caller handles like QuickJS's: drop cached engines, collect, retry once.

use std::borrow::Cow;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::Duration;
use std::thread;

use anyhow::{Context as _, Result, anyhow};

use crate::cite_session::CITEPROC_SESSION_JS;
use crate::citeproc_js::{
    CITEPROC_HELPERS_JS, CITEPROC_WRAP_HEAD_JS, CITEPROC_WRAP_TAIL_JS, JsFormatOutput,
};
use crate::collation::{self, QUICKJS_INTL_SHIM_JS};
use crate::js_bytecode;
use crate::worker_health::{self, EngineFailure, ThreadAlive, WorkerHealth};

const WORKER_THREAD_STACK_BYTES: usize = 16 * 1024 * 1024;
/// Heap cap for the citeproc isolate (QuickJS uses 1 GiB; V8 objects are smaller).
pub(crate) const V8_HEAP_LIMIT_BYTES: usize = 1024 * 1024 * 1024;
/// Above this live heap after a request, cached engines are dropped (as on QuickJS).
const EVICT_ENGINES_ABOVE_BYTES: usize = 512 * 1024 * 1024;
/// After this long without requests, the worker runs one full collection (V8 otherwise keeps
/// a request's garbage until the next allocation-driven GC).
const IDLE_COLLECT_AFTER: Duration = Duration::from_secs(2);
/// Flags always set (before `ZN_V8_FLAGS`): a 1 MB young-generation semi-space cuts ~45 MB of
/// RSS per APA engine at no measurable speed cost for citeproc-js.
const DEFAULT_V8_FLAGS: &str = "--max-semi-space-size=1";
/// Bump to invalidate every snapshot file (format or content of the snapshot changed).
const SNAPSHOT_FORMAT: &str = "zn-v8-snapshot-1";

/// Runs before citeproc-js: console/dump no-ops, and V8's own `Intl.Collator` removed so the
/// ICU4X shim installs its own (V8 has no ICU data here).
const V8_PRELUDE_JS: &str = r#"
if (typeof globalThis.console === "undefined") {
    globalThis.console = { log() {}, warn() {}, error() {}, debug() {} };
}
if (typeof globalThis.dump === "undefined") {
    globalThis.dump = function() {};
}
if (typeof globalThis.Intl === "object" && globalThis.Intl !== null) {
    delete globalThis.Intl.Collator;
}
"#;

/// Text of the exception caught by TryCatch scope `$tc` (message plus stack when available).
macro_rules! exception_text {
    ($tc:expr) => {{
        let tc = $tc;
        if tc.has_terminated() {
            "execution terminated".to_owned()
        } else {
            let msg = tc
                .exception()
                .map(|e| e.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "unknown JavaScript error".to_owned());
            match tc.stack_trace().map(|s| s.to_rust_string_lossy(tc)) {
                Some(stack) if !stack.is_empty() && stack != msg => format!("{msg}\n{stack}"),
                _ => msg,
            }
        }
    }};
}

static V8_INIT: Once = Once::new();

/// V8 shares one read-only heap between all isolates of a process, set up from the snapshot of
/// the first one. Isolates started from *different* snapshots (V8's built-in one, or two of ours)
/// must therefore never be alive at the same time, and a `SnapshotCreator` must run alone
/// (observed otherwise: aborts in the deserializer and in write barriers). The census below
/// enforces that: while isolates are alive, a new one joins their snapshot ("family"), and
/// snapshots are only created while no isolate is alive.
#[derive(Clone)]
pub(crate) enum Family {
    /// V8's built-in snapshot; citeproc-js is then loaded from source.
    BuiltIn,
    /// One of our snapshot file payloads (collator keys + blob).
    Snapshot(std::sync::Arc<Vec<u8>>),
}

impl Family {
    fn same(&self, other: &Family) -> bool {
        match (self, other) {
            (Family::BuiltIn, Family::BuiltIn) => true,
            (Family::Snapshot(a), Family::Snapshot(b)) => {
                std::sync::Arc::ptr_eq(a, b) || a.as_slice() == b.as_slice()
            }
            _ => false,
        }
    }
}

struct Census {
    live: usize,
    creating: bool,
    family: Option<Family>,
}

static CENSUS: Mutex<Census> = Mutex::new(Census {
    live: 0,
    creating: false,
    family: None,
});
static CENSUS_CHANGED: Condvar = Condvar::new();

fn census() -> std::sync::MutexGuard<'static, Census> {
    CENSUS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Held by every running (non-creator) isolate.
pub(crate) struct LiveIsolate;

impl LiveIsolate {
    /// Register a new isolate. When none is alive it uses `preferred`; otherwise it must use
    /// the family of those alive, which is returned (with `true` when it differs: joined).
    fn join(preferred: Family) -> (Self, Family, bool) {
        let mut c = census();
        while c.creating {
            c = CENSUS_CHANGED.wait(c).unwrap_or_else(|p| p.into_inner());
        }
        c.live += 1;
        match &c.family {
            Some(f) if c.live > 1 => {
                let joined = !f.same(&preferred);
                (Self, f.clone(), joined)
            }
            _ => {
                c.family = Some(preferred.clone());
                (Self, preferred, false)
            }
        }
    }
}

impl Drop for LiveIsolate {
    fn drop(&mut self) {
        let mut c = census();
        c.live -= 1;
        if c.live == 0 {
            c.family = None;
        }
        drop(c);
        CENSUS_CHANGED.notify_all();
    }
}

/// Permission to run a `SnapshotCreator` (no other isolate alive).
struct CreationGuard;

impl CreationGuard {
    /// Take it now if no isolate is alive, or (with `wait`) once none is, up to `wait`.
    fn try_begin(wait: Option<Duration>) -> Option<Self> {
        let deadline = wait.map(|w| std::time::Instant::now() + w);
        let mut c = census();
        loop {
            if !c.creating && c.live == 0 {
                c.creating = true;
                return Some(Self);
            }
            let left = deadline?.checked_duration_since(std::time::Instant::now())?;
            c = CENSUS_CHANGED
                .wait_timeout(c, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
}

impl Drop for CreationGuard {
    fn drop(&mut self) {
        census().creating = false;
        CENSUS_CHANGED.notify_all();
    }
}

/// Initialise the V8 platform once per process.
fn init_v8() {
    V8_INIT.call_once(|| {
        let flags = v8_flags();
        if !flags.is_empty() {
            v8::V8::set_flags_from_string(&flags);
        }
        let platform = v8::new_default_platform(0, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

/// Extra V8 flags from `ZN_V8_FLAGS` (tuning experiments, e.g. `--optimize-for-size`); read
/// once, before V8 starts. Part of the snapshot key, since V8 rejects snapshots made with
/// other flags.
fn v8_flags() -> String {
    static FLAGS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FLAGS
        .get_or_init(|| {
            let extra = std::env::var("ZN_V8_FLAGS").unwrap_or_default();
            format!("{DEFAULT_V8_FLAGS} {}", extra.trim()).trim().to_owned()
        })
        .clone()
}

/// Version string of the linked V8.
pub(crate) fn v8_version() -> &'static str {
    v8::V8::get_version()
}

// ---------------------------------------------------------------------------------------------
// Native functions (collation) and the snapshot's external reference table.

fn arg_string(scope: &mut v8::PinScope, args: &v8::FunctionCallbackArguments, i: i32) -> String {
    args.get(i).to_rust_string_lossy(scope)
}

fn collator_new_cb(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let locale = arg_string(scope, &args, 0);
    let sensitivity = arg_string(scope, &args, 1);
    let numeric = arg_string(scope, &args, 2);
    let ignore_punctuation = args.get(3).boolean_value(scope);
    let case_first = arg_string(scope, &args, 4);
    let id = collation::collator_id(&collation::Spec {
        locale: &locale,
        sensitivity: &sensitivity,
        numeric: &numeric,
        ignore_punctuation,
        case_first: &case_first,
    });
    rv.set_int32(id);
}

fn collator_compare_cb(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let id = args.get(0).int32_value(scope).unwrap_or(-1);
    let a = arg_string(scope, &args, 1);
    let b = arg_string(scope, &args, 2);
    rv.set_int32(collation::compare(id, &a, &b));
}

fn external_references() -> Cow<'static, [v8::ExternalReference]> {
    Cow::Owned(vec![
        v8::ExternalReference {
            function: v8::MapFnTo::map_fn_to(collator_new_cb),
        },
        v8::ExternalReference {
            function: v8::MapFnTo::map_fn_to(collator_compare_cb),
        },
    ])
}

// ---------------------------------------------------------------------------------------------
// Isolate + context, with heap-limit protection.

/// Shared with the near-heap-limit callback; boxed so its address stays fixed.
struct OomState {
    hit: AtomicBool,
    handle: v8::IsolateHandle,
}

unsafe extern "C" fn near_heap_limit(data: *mut c_void, current: usize, _initial: usize) -> usize {
    // SAFETY: `data` is the `OomState` owned by the `V8Engine` that registered this callback;
    // it outlives the isolate's use of it (removed before the isolate is dropped).
    let state = unsafe { &*(data as *const OomState) };
    state.hit.store(true, Ordering::SeqCst);
    state.handle.terminate_execution();
    // Headroom so the terminated script can unwind; restored once the heap is collected.
    current.saturating_mul(2)
}

/// An [`EngineFailure`] (time limit) passes through unchanged so callers can tell it from a
/// JavaScript error; anything else is reworded by `wrap`.
fn keep_failure(err: anyhow::Error, wrap: impl FnOnce(anyhow::Error) -> anyhow::Error) -> anyhow::Error {
    if worker_health::engine_failure(&err).is_some() {
        err
    } else {
        wrap(err)
    }
}

/// One V8 isolate with the citeproc context. Field order is drop order.
pub(crate) struct V8Engine {
    context: v8::Global<v8::Context>,
    isolate: v8::OwnedIsolate,
    oom: Box<OomState>,
    heap_limit: usize,
    limit_raised: bool,
    /// The worker's request time limit (`None` outside a worker, e.g. a snapshot creator).
    health: Option<Arc<WorkerHealth>>,
    /// Last: released after the isolate is gone (`None` for a snapshot creator).
    _live: Option<LiveIsolate>,
}

fn create_params(heap_limit: usize) -> v8::CreateParams {
    v8::CreateParams::default()
        .heap_limits(0, heap_limit)
        .external_references(external_references())
}

impl V8Engine {
    /// Restore from `snapshot` or start empty; the default context is created (from the
    /// snapshot when given).
    fn new(snapshot: Option<Vec<u8>>, heap_limit: usize, live: LiveIsolate) -> Self {
        init_v8();
        let mut params = create_params(heap_limit);
        if let Some(blob) = snapshot {
            params = params.snapshot_blob(blob.into());
        }
        Self::from_isolate(v8::Isolate::new(params), heap_limit, Some(live))
    }

    /// After an out-of-memory termination: let JS run again (the heap limit stays raised until
    /// the next [`Self::collect`]).
    fn finish_termination(&mut self) -> bool {
        if self.oom.hit.swap(false, Ordering::SeqCst) {
            self.isolate.cancel_terminate_execution();
            self.limit_raised = true;
            true
        } else {
            false
        }
    }

    /// Evaluate a global script (sloppy mode).
    pub(crate) fn eval(&mut self, source: &str, name: &str) -> Result<()> {
        let res = {
            let isolate = &mut self.isolate;
            v8::scope_with_context!(let scope, isolate, &self.context);
            v8::tc_scope!(let tc, scope);
            let run = v8::String::new(tc, source)
                .and_then(|code| v8::Script::compile(tc, code, None))
                .and_then(|script| script.run(tc));
            match run {
                Some(_) => Ok(()),
                None => Err(exception_text!(tc)),
            }
        };
        self.map_error(res).map_err(|e| keep_failure(e, |e| anyhow!("evaluating {name} failed: {e}")))
    }

    /// Call global function `name` with string arguments; it must return a string.
    pub(crate) fn call(&mut self, name: &str, args: &[&str]) -> Result<String> {
        let res = {
            let isolate = &mut self.isolate;
            v8::scope_with_context!(let scope, isolate, &self.context);
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let key = v8::String::new(tc, name).unwrap();
            match global.get(tc, key.into()).and_then(|f| v8::Local::<v8::Function>::try_from(f).ok()) {
                None => Err(format!("missing global {name}")),
                Some(func) => {
                    let mut argv: Vec<v8::Local<v8::Value>> = Vec::with_capacity(args.len());
                    let mut ok = true;
                    for a in args {
                        match v8::String::new(tc, a) {
                            Some(s) => argv.push(s.into()),
                            None => ok = false,
                        }
                    }
                    if !ok {
                        Err("argument too large for a JavaScript string".to_owned())
                    } else {
                        let recv = v8::undefined(tc).into();
                        match func.call(tc, recv, &argv) {
                            Some(v) => Ok(v.to_rust_string_lossy(tc)),
                            None => Err(exception_text!(tc)),
                        }
                    }
                }
            }
        };
        self.map_error(res).map_err(|e| keep_failure(e, |e| anyhow!("{name} threw JS error: {e}")))
    }

    /// Evaluate a boolean/number expression (tests and sanity checks).
    pub(crate) fn eval_f64(&mut self, source: &str) -> Option<f64> {
        let isolate = &mut self.isolate;
        v8::scope_with_context!(let scope, isolate, &self.context);
        v8::tc_scope!(let tc, scope);
        let code = v8::String::new(tc, source)?;
        let v = v8::Script::compile(tc, code, None)?.run(tc)?;
        if v.is_boolean() {
            return Some(if v.boolean_value(tc) { 1.0 } else { 0.0 });
        }
        v.number_value(tc)
    }

    /// Turn a failed call into an error; an out-of-memory termination reads "out of memory".
    fn map_error<T>(&mut self, res: std::result::Result<T, String>) -> Result<T> {
        let terminated = self.finish_termination();
        if terminated {
            return Err(anyhow!(
                "out of memory: the citation engine reached its {} MB heap limit",
                self.heap_limit / (1024 * 1024)
            ));
        }
        if let Some(health) = &self.health {
            if health.take_stop() {
                // The watchdog stopped the script: let JS run again for the next call.
                self.isolate.cancel_terminate_execution();
            }
            if health.take_timeout() {
                return Err(EngineFailure::timed_out(health.timeout()));
            }
        }
        res.map_err(|e| anyhow!("{e}"))
    }

    /// Live JavaScript heap in bytes (cheap: no heap walk).
    pub(crate) fn used_heap(&mut self) -> usize {
        self.isolate.get_heap_statistics().used_heap_size()
    }

    /// Full collection; also lowers a heap limit raised by an out-of-memory termination.
    pub(crate) fn collect(&mut self) {
        self.isolate.low_memory_notification();
        if self.limit_raised {
            self.limit_raised = false;
            self.isolate
                .remove_near_heap_limit_callback(near_heap_limit, self.heap_limit);
            self.isolate.add_near_heap_limit_callback(
                near_heap_limit,
                &*self.oom as *const OomState as *mut c_void,
            );
        }
    }

    /// Drop cached `CSL.Engine`s only (document sessions stay).
    pub(crate) fn clear_engine_cache(&mut self) {
        let _ = self.eval(
            "globalThis.__znClearEngineCache && globalThis.__znClearEngineCache()",
            "clear-engine-cache",
        );
    }

    /// Drop cached `CSL.Engine`s (and, once sessions are installed, all but the newest session).
    pub(crate) fn clear_engines(&mut self) {
        let _ = self.eval(
            "globalThis.__znClearEngines && globalThis.__znClearEngines()",
            "clear-engines",
        );
    }
}

impl Drop for V8Engine {
    fn drop(&mut self) {
        // The callback's data pointer dies with `self.oom`.
        self.isolate.remove_near_heap_limit_callback(near_heap_limit, 0);
    }
}


// ---------------------------------------------------------------------------------------------
// Loading citeproc-js and the glue.

impl V8Engine {
    /// Define `__znCollatorNew` / `__znCollatorCompare` (captured and removed by the shim).
    fn install_natives(&mut self) -> Result<()> {
        let isolate = &mut self.isolate;
        v8::scope_with_context!(let scope, isolate, &self.context);
        let global = scope.get_current_context().global(scope);
        let new_fn = v8::FunctionTemplate::new(scope, collator_new_cb)
            .get_function(scope)
            .ok_or_else(|| anyhow!("could not create __znCollatorNew"))?;
        let cmp_fn = v8::FunctionTemplate::new(scope, collator_compare_cb)
            .get_function(scope)
            .ok_or_else(|| anyhow!("could not create __znCollatorCompare"))?;
        for (name, f) in [("__znCollatorNew", new_fn), ("__znCollatorCompare", cmp_fn)] {
            let key = v8::String::new(scope, name).unwrap();
            global
                .set(scope, key.into(), f.into())
                .ok_or_else(|| anyhow!("could not install {name}"))?;
        }
        Ok(())
    }

    /// Run the prelude, the collation shim, citeproc-js and the shared glue (helpers + sessions).
    fn load_citeproc(&mut self, citeproc_source: &str) -> Result<()> {
        self.eval(V8_PRELUDE_JS, "prelude.js")?;
        self.install_natives()?;
        self.eval(QUICKJS_INTL_SHIM_JS, "quickjs_intl_shim.js")?;
        let loader = format!("{CITEPROC_WRAP_HEAD_JS}{citeproc_source}{CITEPROC_WRAP_TAIL_JS}");
        self.eval(&loader, "citeproc_commonjs.js")?;
        self.eval(CITEPROC_HELPERS_JS, "citeproc_helpers.js")?;
        self.eval(CITEPROC_SESSION_JS, "citeproc_session.js")?;
        self.check_loaded()
    }

    fn check_loaded(&mut self) -> Result<()> {
        let ok = self.eval_f64(
            "typeof globalThis.__znFormatItems === 'function' && \
             typeof globalThis.__znFormatDocument === 'function' && \
             typeof globalThis.__znSession === 'function' && \
             'x'.localeCompare('y') === -1",
        );
        if ok == Some(1.0) {
            Ok(())
        } else {
            Err(anyhow!("citeproc-js glue is not installed"))
        }
    }

    /// Build (and cache) the `CSL.Engine` for each style/locale pair.
    fn warm(&mut self, styles: &[(String, String)]) -> Result<()> {
        for (style_xml, locale_xml) in styles {
            self.call(
                "__znFormatItems",
                &[style_xml, locale_xml, PREWARM_ITEMS_JSON, "both", "text"],
            )?;
        }
        Ok(())
    }

    /// Turn a snapshot-creator engine into a startup snapshot of its context.
    fn into_snapshot(self) -> Result<Vec<u8>> {
        let this = std::mem::ManuallyDrop::new(self);
        // SAFETY: `this` is never used or dropped again; each field is moved out exactly once.
        let (context, mut isolate, oom) = unsafe {
            (
                std::ptr::read(&this.context),
                std::ptr::read(&this.isolate),
                std::ptr::read(&this.oom),
            )
        };
        isolate.remove_near_heap_limit_callback(near_heap_limit, 0);
        drop(oom);
        {
            v8::scope!(let scope, &mut isolate);
            let ctx = v8::Local::new(scope, &context);
            scope.set_default_context(ctx);
        }
        drop(context);
        isolate
            .create_blob(v8::FunctionCodeHandling::Keep)
            .map(|blob| blob.to_vec())
            .ok_or_else(|| anyhow!("V8 could not create the startup snapshot"))
    }
}

/// One small item formatted to warm an engine (same as the QuickJS worker's prewarm).
const PREWARM_ITEMS_JSON: &str = r#"[{"id":"zn-prewarm","type":"article-journal","title":"Warm-up","author":[{"family":"Zinc","given":"A"}],"container-title":"Journal","issued":{"date-parts":[[2024]]}}]"#;

// ---------------------------------------------------------------------------------------------
// Startup snapshots.

/// Key of a snapshot of `citeproc_source` (+ glue) with engines for `warm` already built.
fn snapshot_key(citeproc_source: &str, warm: &[(String, String)]) -> String {
    let flags = v8_flags();
    let mut parts: Vec<&[u8]> = vec![
        citeproc_source.as_bytes(),
        CITEPROC_WRAP_HEAD_JS.as_bytes(),
        CITEPROC_WRAP_TAIL_JS.as_bytes(),
        CITEPROC_HELPERS_JS.as_bytes(),
        CITEPROC_SESSION_JS.as_bytes(),
        QUICKJS_INTL_SHIM_JS.as_bytes(),
        V8_PRELUDE_JS.as_bytes(),
        v8_version().as_bytes(),
        SNAPSHOT_FORMAT.as_bytes(),
        flags.as_bytes(),
    ];
    for (style, locale) in warm {
        parts.push(style.as_bytes());
        parts.push(locale.as_bytes());
    }
    js_bytecode::cache_key(&parts)
}

/// Shipped snapshot next to its source: `x.js` -> `x.v8snap`.
pub(crate) fn shipped_snapshot_path(js: &Path) -> PathBuf {
    js.with_extension("v8snap")
}

fn cache_snapshot_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("citeproc-v8-{key}.snap"))
}

/// Snapshot file payload: collator keys (JSON, u32 LE length first), then the V8 blob.
fn encode_payload(collators: &[String], blob: &[u8]) -> Vec<u8> {
    let keys = serde_json::to_vec(collators).unwrap_or_else(|_| b"[]".to_vec());
    let mut out = Vec::with_capacity(4 + keys.len() + blob.len());
    out.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    out.extend_from_slice(&keys);
    out.extend_from_slice(blob);
    out
}

fn decode_payload(payload: &[u8]) -> Option<(Vec<String>, Vec<u8>)> {
    let len = u32::from_le_bytes(payload.get(..4)?.try_into().ok()?) as usize;
    let keys: Vec<String> = serde_json::from_slice(payload.get(4..4 + len)?).ok()?;
    let blob = payload.get(4 + len..)?;
    (!blob.is_empty()).then(|| (keys, blob.to_vec()))
}

/// Create a startup snapshot (encoded payload) on the calling thread, which must not have
/// used the collation registry yet (snapshot collator ids are recorded from it).
fn create_snapshot_payload_here(citeproc_source: &str, warm: &[(String, String)]) -> Result<Vec<u8>> {
    init_v8();
    // The creator takes the external references itself.
    let params = v8::CreateParams::default().heap_limits(0, V8_HEAP_LIMIT_BYTES);
    let isolate = v8::Isolate::snapshot_creator(Some(external_references()), Some(params));
    let mut engine = V8Engine::from_isolate(isolate, V8_HEAP_LIMIT_BYTES, None);
    engine.load_citeproc(citeproc_source)?;
    engine.warm(warm)?;
    let collators = collation::registry_keys();
    let blob = engine.into_snapshot()?;
    Ok(encode_payload(&collators, &blob))
}

/// Create a startup snapshot payload on a fresh thread; the caller holds the creation guard.
fn create_snapshot_payload(
    _guard: &CreationGuard,
    citeproc_source: &str,
    warm: &[(String, String)],
) -> Result<Vec<u8>> {
    let source = citeproc_source.to_owned();
    let warm = warm.to_vec();
    thread::Builder::new()
        .name("zn-citeproc-v8-snapshot".to_owned())
        .stack_size(WORKER_THREAD_STACK_BYTES)
        .spawn(move || create_snapshot_payload_here(&source, &warm))
        .context("failed to spawn the V8 snapshot thread")?
        .join()
        .map_err(|_| anyhow!("V8 snapshot thread panicked"))?
}

/// Packaging entry point: write a startup snapshot of `citeproc_js_path` (plus the glue) to
/// `out`, then check that it starts and formats. Returns the file payload size.
pub(crate) fn write_shipped_snapshot(citeproc_js_path: &Path, out: &Path) -> Result<usize> {
    let source = fs::read_to_string(citeproc_js_path)
        .with_context(|| format!("failed to read {}", citeproc_js_path.display()))?;
    let guard = CreationGuard::try_begin(Some(Duration::from_secs(600)))
        .ok_or_else(|| anyhow!("other JavaScript engines kept running; no snapshot written"))?;
    let payload = create_snapshot_payload(&guard, &source, &[])?;
    drop(guard);
    let key = snapshot_key(&source, &[]);
    js_bytecode::write_file_atomic(out, &key, &payload)
        .with_context(|| format!("failed to write {}", out.display()))?;
    let worker = V8Worker::spawn_with(
        citeproc_js_path,
        V8Options {
            shipped: Some(out.to_path_buf()),
            cache_dir: None,
            ..V8Options::default()
        },
    )?;
    if !matches!(worker.start_kind(), StartKind::ShippedSnapshot | StartKind::Joined) {
        return Err(anyhow!("the written V8 snapshot was not usable"));
    }
    Ok(payload.len())
}

impl V8Engine {
    fn from_isolate(
        mut isolate: v8::OwnedIsolate,
        heap_limit: usize,
        live: Option<LiveIsolate>,
    ) -> Self {
        let context = {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            v8::Global::new(scope, context)
        };
        let oom = Box::new(OomState {
            hit: AtomicBool::new(false),
            handle: isolate.thread_safe_handle(),
        });
        isolate.add_near_heap_limit_callback(
            near_heap_limit,
            &*oom as *const OomState as *mut c_void,
        );
        Self {
            context,
            isolate,
            oom,
            heap_limit,
            limit_raised: false,
            health: None,
            _live: live,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The worker thread.

/// How the worker's isolate started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartKind {
    Source,
    /// No snapshot existed: one was created (and saved to the cache) and the isolate started
    /// from it.
    CreatedSnapshot,
    /// Other isolates of this process were alive, so this one uses their snapshot (V8 allows
    /// only one at a time).
    Joined,
    ShippedSnapshot,
    CachedSnapshot,
}

#[derive(Clone)]
pub(crate) struct V8Options {
    /// Snapshot shipped next to `citeproc_commonjs.js` (`None`: not looked for).
    pub shipped: Option<PathBuf>,
    /// Folder for the first-run snapshot (`None`: no cache).
    pub cache_dir: Option<PathBuf>,
    pub heap_limit: usize,
    /// Style/locale XML pairs whose engines the cached snapshot holds already built.
    pub warm: Vec<(String, String)>,
    /// Time limit for one request.
    pub timeout: Duration,
}

impl Default for V8Options {
    fn default() -> Self {
        Self {
            shipped: None,
            cache_dir: None,
            heap_limit: V8_HEAP_LIMIT_BYTES,
            warm: Vec::new(),
            timeout: worker_health::DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

enum Request {
    FormatItems {
        args: [String; 5],
        reply: Sender<Result<JsFormatOutput>>,
    },
    FormatDocument {
        args: [String; 5],
        reply: Sender<Result<JsFormatOutput>>,
    },
    /// Run a closure on the worker thread (document sessions); it sends its own reply.
    Run(Box<dyn FnOnce(&mut V8Engine) + Send>),
    Shutdown,
}

/// Handle to the persistent V8 citeproc-js thread.
pub(crate) struct V8Worker {
    tx: Mutex<Sender<Request>>,
    health: Arc<WorkerHealth>,
    start: StartKind,
}

impl V8Worker {
    /// Spawn as the app does: from the snapshot shipped next to `citeproc_js_path` if there is
    /// one, else from source (V8 compiles lazily, so loading citeproc-js takes ~20 ms; a plain
    /// snapshot saves almost nothing). With `warm` styles, a snapshot holding their engines
    /// already built is kept in the app cache folder, created on the first start (seconds, once)
    /// and cutting the first citation in those styles from ~0.6 s to ~0.2 s.
    pub fn spawn(
        citeproc_js_path: &Path,
        warm: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<Self> {
        Self::spawn_with(
            citeproc_js_path,
            V8Options {
                shipped: Some(shipped_snapshot_path(citeproc_js_path)),
                cache_dir: if warm.is_empty() {
                    None
                } else {
                    js_bytecode::cache_dir()
                },
                warm,
                timeout,
                ..V8Options::default()
            },
        )
    }

    pub fn spawn_with(citeproc_js_path: &Path, opts: V8Options) -> Result<Self> {
        let source = fs::read_to_string(citeproc_js_path).with_context(|| {
            format!(
                "failed to read citeproc-js bundle at {}",
                citeproc_js_path.display()
            )
        })?;
        let (tx, rx) = mpsc::channel::<Request>();
        let (init_tx, init_rx) = mpsc::channel::<Result<StartKind>>();
        let health = WorkerHealth::new(opts.timeout);
        let thread_health = Arc::clone(&health);
        thread::Builder::new()
            .name("zn-citeproc-v8".to_owned())
            .stack_size(WORKER_THREAD_STACK_BYTES)
            .spawn(move || {
                // Dropped last: marks the worker dead (and ends the watchdog) however the
                // thread ends.
                let _alive = ThreadAlive(Arc::clone(&thread_health));
                let (mut engine, kind) = match start_engine(&source, &opts) {
                    Ok(started) => started,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };
                engine.health = Some(Arc::clone(&thread_health));
                let handle = engine.isolate.thread_safe_handle();
                if let Err(e) = thread_health.spawn_watchdog("zn-citeproc-v8-watchdog", move || {
                    handle.terminate_execution();
                }) {
                    let _ = init_tx.send(Err(anyhow!("failed to start the V8 watchdog: {e}")));
                    return;
                }
                let _ = init_tx.send(Ok(kind));
                let mut dirty = false;
                loop {
                    let req = match rx.recv_timeout(IDLE_COLLECT_AFTER) {
                        Ok(req) => req,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            // Idle: collect once so the heap (and RSS) shrinks to the live set.
                            if dirty {
                                engine.collect();
                                dirty = false;
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    if matches!(req, Request::Shutdown) {
                        break;
                    }
                    dirty = true;
                    // V8 may act on a stop lazily; none may carry over into this request.
                    engine.isolate.cancel_terminate_execution();
                    thread_health.begin();
                    // A panic fails only this request (its reply channel is dropped, so the
                    // caller gets an error); the worker keeps serving.
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        serve(req, &mut engine)
                    }));
                    let stopped = thread_health.end();
                    if stopped {
                        // A stop requested by the watchdog must not hit the next request.
                        engine.isolate.cancel_terminate_execution();
                    }
                    if let Err(payload) = &outcome {
                        log::error!(
                            "citeproc-js request failed unexpectedly: {}",
                            worker_health::panic_message(payload.as_ref())
                        );
                    }
                    if stopped || outcome.is_err() {
                        // The script was cut off mid-run: its cached engine may be half-updated.
                        engine.clear_engine_cache();
                    }
                }
            })
            .context("failed to spawn zn-citeproc-v8 worker thread")?;
        let start = init_rx
            .recv()
            .map_err(|_| anyhow!("zn-citeproc-v8 worker thread exited during startup"))??;
        Ok(Self {
            tx: Mutex::new(tx),
            health,
            start,
        })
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

    /// Stop the worker thread and wait until it has exited (tests: a dead worker).
    #[cfg(test)]
    pub fn shut_down_for_test(&self) {
        let _ = self.send(Request::Shutdown);
        while self.health.is_alive() {
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn start_kind(&self) -> StartKind {
        self.start
    }

    fn send(&self, req: Request) -> Result<()> {
        self.tx
            .lock()
            .map_err(|_| anyhow!("citeproc worker channel mutex poisoned"))?
            .send(req)
            .map_err(|_| {
                self.health.mark_dead();
                EngineFailure::stopped()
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
        let (reply, rx) = mpsc::channel();
        let args = [style_xml, locale_xml, items_json, mode, output_format].map(str::to_owned);
        self.send(Request::FormatItems { args, reply })?;
        self.health.await_reply(&rx)?
    }

    pub fn format_document(
        &self,
        style_xml: &str,
        locale_xml: &str,
        items_json: &str,
        clusters_json: &str,
        output_format: &str,
    ) -> Result<JsFormatOutput> {
        let (reply, rx) = mpsc::channel();
        let args =
            [style_xml, locale_xml, items_json, clusters_json, output_format].map(str::to_owned);
        self.send(Request::FormatDocument { args, reply })?;
        self.health.await_reply(&rx)?
    }

    /// Queue a warm-up for the style + locale and return at once (see the QuickJS worker).
    pub fn prewarm(&self, style_xml: &str, locale_xml: &str) -> Result<()> {
        let (reply, _rx) = mpsc::channel();
        let args = [style_xml, locale_xml, PREWARM_ITEMS_JSON, "both", "text"].map(str::to_owned);
        self.send(Request::FormatItems { args, reply })
    }

    /// `CSL.Engine`s built so far; waits for every request queued before it.
    #[cfg(test)]
    pub fn engine_builds(&self) -> u64 {
        self.run(|e| e.eval_f64("globalThis.__znEngineBuilds()").unwrap_or(-1.0) as u64)
            .unwrap_or(0)
    }

    /// Run `f` on the worker thread (which owns the isolate) and wait for its result.
    pub(crate) fn run<R, F>(&self, f: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&mut V8Engine) -> R + Send + 'static,
    {
        let (reply, rx) = mpsc::channel();
        self.send(Request::Run(Box::new(move |engine| {
            let _ = reply.send(f(engine));
        })))?;
        self.health.await_reply(&rx)
    }
}

impl Drop for V8Worker {
    fn drop(&mut self) {
        let _ = self.send(Request::Shutdown);
    }
}

pub(crate) use worker_health::is_out_of_memory;

/// Handle one request on the worker thread (`Shutdown` is handled by the loop).
fn serve(req: Request, engine: &mut V8Engine) {
    match req {
        Request::FormatItems { args, reply } => {
            let _ = reply.send(format_with_retry(engine, "__znFormatItems", &args));
        }
        Request::FormatDocument { args, reply } => {
            let _ = reply.send(format_with_retry(engine, "__znFormatDocument", &args));
        }
        Request::Run(job) => {
            job(engine);
            // As on QuickJS: a session operation can leave a large heap behind.
            relieve_memory(engine, false);
        }
        Request::Shutdown => {}
    }
}

fn format_with_retry(engine: &mut V8Engine, func: &str, args: &[String; 5]) -> Result<JsFormatOutput> {
    let call = |engine: &mut V8Engine| -> Result<JsFormatOutput> {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let raw = engine.call(func, &refs)?;
        serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse {func} JSON output: {raw}"))
    };
    let mut res = call(engine);
    if matches!(&res, Err(e) if is_out_of_memory(e)) {
        // Heap exhausted: drop cached engines, collect, retry once.
        relieve_memory(engine, true);
        res = call(engine);
    }
    relieve_memory(engine, false);
    res
}

/// Between requests: V8 collects garbage itself, so only a large live heap (many cached
/// styles) or a raised heap limit (after an out-of-memory termination) needs action.
fn relieve_memory(engine: &mut V8Engine, force_evict: bool) {
    let before = engine.used_heap();
    if force_evict || before > EVICT_ENGINES_ABOVE_BYTES {
        engine.clear_engines();
        engine.collect();
        log::debug!(
            "citeproc V8 heap: {before} -> {} bytes (evict={force_evict})",
            engine.used_heap()
        );
    } else if engine.limit_raised {
        engine.collect();
    }
}

/// Start the isolate: shipped snapshot, cached snapshot, then source (writing the cache).
fn start_engine(source: &str, opts: &V8Options) -> Result<(V8Engine, StartKind)> {
    let cache_key = snapshot_key(source, &opts.warm);
    let cache_file = opts.cache_dir.as_deref().map(|d| cache_snapshot_path(d, &cache_key));
    let load = |path: &Path, key: &str, kind: StartKind| {
        let payload = js_bytecode::read_valid(path, key)?;
        decode_payload(&payload)?;
        log::debug!("citeproc-js (V8) snapshot {}", path.display());
        Some((Family::Snapshot(std::sync::Arc::new(payload)), kind))
    };
    // Snapshot with no engines built: shipped next to citeproc-js, or in the cache.
    let plain = || {
        let shipped = opts
            .shipped
            .as_deref()
            .and_then(|p| load(p, &snapshot_key(source, &[]), StartKind::ShippedSnapshot));
        shipped.or_else(|| {
            let file = cache_file.as_deref().filter(|_| opts.warm.is_empty())?;
            load(file, &cache_key, StartKind::CachedSnapshot)
        })
    };
    let mut preferred = if opts.warm.is_empty() {
        plain()
    } else {
        // A snapshot with the warm engines lives only in the cache.
        cache_file
            .as_deref()
            .and_then(|f| load(f, &cache_key, StartKind::CachedSnapshot))
    };

    // No snapshot of the kind wanted: create it now (only possible while no other isolate
    // runs), save it to the cache and start from it, so later starts skip that work.
    if preferred.is_none()
        && let (Some(dir), Some(file)) = (opts.cache_dir.as_deref(), cache_file.as_deref())
        && let Some(guard) = CreationGuard::try_begin(None)
    {
        let created = create_snapshot_payload(&guard, source, &opts.warm);
        drop(guard);
        match created {
            Ok(payload) => {
                match js_bytecode::write_file_atomic(file, &cache_key, &payload) {
                    Ok(()) => remove_other_snapshots(dir, file),
                    Err(err) => log::debug!("could not write the citeproc-js V8 snapshot: {err}"),
                }
                preferred = Some((
                    Family::Snapshot(std::sync::Arc::new(payload)),
                    StartKind::CreatedSnapshot,
                ));
            }
            Err(err) => log::debug!("could not create the citeproc-js V8 snapshot: {err:#}"),
        }
    }
    if preferred.is_none() && !opts.warm.is_empty() {
        preferred = plain();
    }

    let (preferred, kind) = preferred.unwrap_or((Family::BuiltIn, StartKind::Source));
    let (live, family, joined) = LiveIsolate::join(preferred);
    let kind = if joined { StartKind::Joined } else { kind };
    let engine = match family {
        Family::Snapshot(payload) => restore(&payload, opts.heap_limit, live)?,
        Family::BuiltIn => {
            let mut engine = V8Engine::new(None, opts.heap_limit, live);
            engine.load_citeproc(source)?;
            engine
        }
    };
    Ok((engine, kind))
}

/// Start an isolate from a snapshot file payload.
fn restore(payload: &[u8], heap_limit: usize, live: LiveIsolate) -> Result<V8Engine> {
    let (collators, blob) =
        decode_payload(payload).ok_or_else(|| anyhow!("malformed snapshot payload"))?;
    if !collation::restore_keys(&collators) {
        return Err(anyhow!("collator ids differ"));
    }
    let mut engine = V8Engine::new(Some(blob), heap_limit, live);
    engine.check_loaded()?;
    Ok(engine)
}

fn remove_other_snapshots(dir: &Path, keep: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("citeproc-v8-") && name.ends_with(".snap") && entry.path() != keep {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const GOLDEN: &str = include_str!("../js/citeproc_golden.json");
    const COLLATION_GOLDEN: &str = include_str!("../js/citeproc_collation_golden.json");
    const APA: &str = include_str!("../tests/fixtures/apa.csl");
    const VANCOUVER: &str = include_str!("../tests/fixtures/vancouver.csl");
    const LOCALE: &str = include_str!("../tests/fixtures/locales-en-US.xml");

    fn require_citeproc_path() -> Option<PathBuf> {
        crate::require_citeproc_path()
    }

    fn temp_cache(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zn-citeproc-v8-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn opts(cache_dir: Option<PathBuf>) -> V8Options {
        V8Options {
            cache_dir,
            ..V8Options::default()
        }
    }

    /// Write the cache snapshot for `warm` (waits until no other isolate of the test binary runs).
    fn write_cache_snapshot(dir: &Path, source: &str, warm: &[(String, String)]) -> usize {
        let guard = CreationGuard::try_begin(Some(Duration::from_secs(600))).expect("creation slot");
        let payload = create_snapshot_payload(&guard, source, warm).unwrap();
        drop(guard);
        let key = snapshot_key(source, warm);
        js_bytecode::write_file_atomic(&cache_snapshot_path(dir, &key), &key, &payload).unwrap();
        payload.len()
    }

    /// `want`, unless other tests' isolates were alive and this worker joined their snapshot.
    fn assert_kind(w: &V8Worker, want: StartKind) {
        if w.start_kind() != StartKind::Joined {
            assert_eq!(w.start_kind(), want);
        }
    }

    fn strings(v: &serde_json::Value) -> Vec<String> {
        serde_json::from_value(v.clone()).unwrap()
    }

    /// Every golden case (recorded from the browser glue) on this worker.
    fn assert_matches_golden(worker: &V8Worker) {
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();
        let clusters = golden["clusters"].to_string();
        for (style_name, xml) in [("apa", APA), ("vancouver", VANCOUVER)] {
            for fmt in ["text", "html"] {
                let exp = &golden["expected"][format!("{style_name}/{fmt}/items")];
                let got = worker.format_items(xml, LOCALE, &items, "both", fmt).unwrap();
                assert_eq!(got.citations, strings(&exp["citations"]), "{style_name}/{fmt}/items");
                assert_eq!(got.bibliography, exp["bibliography"].as_str().unwrap());
                let exp = &golden["expected"][format!("{style_name}/{fmt}/document")];
                let got = worker
                    .format_document(xml, LOCALE, &items, &clusters, fmt)
                    .unwrap();
                assert_eq!(got.citations, strings(&exp["citations"]), "{style_name}/{fmt}/document");
                assert_eq!(got.bibliography, exp["bibliography"].as_str().unwrap());
            }
        }
    }

    fn assert_collation_golden(worker: &V8Worker) {
        let golden: serde_json::Value = serde_json::from_str(COLLATION_GOLDEN).unwrap();
        let items = golden["items"].to_string();
        let got = worker.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        let order: Vec<&str> = got
            .bibliography
            .lines()
            .map(|l| l.split(',').next().unwrap_or(""))
            .collect();
        let want = strings(&golden["order"]);
        assert_eq!(order, want, "bibliography order");
        assert_eq!(got.bibliography, golden["expected"]["bibliography"].as_str().unwrap());
        assert_eq!(got.citations, [golden["expected"]["citations"][0].as_str().unwrap()]);
    }

    #[test]
    fn source_and_snapshot_workers_match_golden_and_collation_output() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("golden");
        let first = V8Worker::spawn_with(&path, opts(None)).unwrap();
        assert_kind(&first, StartKind::Source);
        assert_matches_golden(&first);
        assert_collation_golden(&first);
        drop(first);
        let source = fs::read_to_string(&path).unwrap();
        write_cache_snapshot(&dir, &source, &[]);
        // Collation ids recorded in the snapshot must survive into the restoring thread.
        let second = V8Worker::spawn_with(&path, opts(Some(dir.clone()))).unwrap();
        assert_kind(&second, StartKind::CachedSnapshot);
        assert_collation_golden(&second);
        assert_matches_golden(&second);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_or_foreign_snapshot_is_not_used() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("corrupt");
        fs::create_dir_all(&dir).unwrap();
        let source = fs::read_to_string(&path).unwrap();
        let key = snapshot_key(&source, &[]);
        let file = cache_snapshot_path(&dir, &key);
        // A flipped byte fails the checksum; a foreign key is ignored.
        js_bytecode::write_file_atomic(&file, &key, &encode_payload(&[], b"not a snapshot")).unwrap();
        let mut bytes = fs::read(&file).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&file, &bytes).unwrap();
        let shipped = dir.join("shipped.v8snap");
        js_bytecode::write_file_atomic(&shipped, "0000000000000000", b"xx").unwrap();
        let w = V8Worker::spawn_with(
            &path,
            V8Options {
                shipped: Some(shipped),
                cache_dir: Some(dir.clone()),
                ..V8Options::default()
            },
        )
        .unwrap();
        // Source, or a fresh snapshot when no other test's isolate was running.
        assert!(
            matches!(
                w.start_kind(),
                StartKind::Source | StartKind::CreatedSnapshot | StartKind::Joined
            ),
            "{:?}",
            w.start_kind()
        );
        assert_collation_golden(&w);
        if w.start_kind() == StartKind::CreatedSnapshot {
            assert!(js_bytecode::read_valid(&file, &key).is_some(), "rewritten");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shipped_snapshot_is_written_and_used() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("shipped");
        fs::create_dir_all(&dir).unwrap();
        let js = dir.join("citeproc_commonjs.js");
        fs::copy(&path, &js).unwrap();
        let n = write_shipped_snapshot(&js, &shipped_snapshot_path(&js)).unwrap();
        assert!(n > 1_000_000, "snapshot is {n} bytes");
        let w = V8Worker::spawn_with(
            &js,
            V8Options {
                shipped: Some(shipped_snapshot_path(&js)),
                ..V8Options::default()
            },
        )
        .unwrap();
        assert_kind(&w, StartKind::ShippedSnapshot);
        assert_matches_golden(&w);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn warm_snapshot_holds_a_built_engine() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("warm");
        fs::create_dir_all(&dir).unwrap();
        let warm = vec![(APA.to_owned(), LOCALE.to_owned())];
        let source = fs::read_to_string(&path).unwrap();
        write_cache_snapshot(&dir, &source, &warm);
        let w = V8Worker::spawn_with(
            &path,
            V8Options {
                cache_dir: Some(dir.clone()),
                warm,
                ..V8Options::default()
            },
        )
        .unwrap();
        assert_kind(&w, StartKind::CachedSnapshot);
        if w.start_kind() != StartKind::Joined {
            assert_eq!(w.engine_builds(), 1, "APA engine comes from the snapshot");
            assert_collation_golden(&w);
            assert_eq!(w.engine_builds(), 1, "and is reused");
        }
        assert_matches_golden(&w);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prewarm_builds_the_engine_once_and_leaves_output_unchanged() {
        let Some(path) = require_citeproc_path() else { return };
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        let items = golden["items"].to_string();
        let w = V8Worker::spawn_with(&path, opts(None)).unwrap();
        assert_eq!(w.engine_builds(), 0);
        w.prewarm(APA, LOCALE).unwrap();
        w.prewarm(APA, LOCALE).unwrap();
        assert_eq!(w.engine_builds(), 1);
        let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        assert_eq!(w.engine_builds(), 1);
        let exp = &golden["expected"]["apa/text/items"];
        assert_eq!(got.citations, strings(&exp["citations"]));
        assert_eq!(got.bibliography, exp["bibliography"].as_str().unwrap());
        assert_matches_golden(&w);
        assert_eq!(w.engine_builds(), 2, "only vancouver is new");
    }

    /// A runaway script hits the heap cap: the call fails with "out of memory" instead of
    /// aborting the process, and the worker keeps formatting afterwards.
    #[test]
    fn heap_limit_terminates_runaway_script_and_worker_recovers() {
        let Some(path) = require_citeproc_path() else { return };
        let w = V8Worker::spawn_with(
            &path,
            V8Options {
                heap_limit: 256 * 1024 * 1024,
                ..V8Options::default()
            },
        )
        .unwrap();
        for _ in 0..2 {
            let err = w
                .run(|e| {
                    e.eval(
                        "globalThis.__hog = []; for (;;) { globalThis.__hog.push(new Array(1e5).fill({})); }",
                        "hog.js",
                    )
                })
                .unwrap()
                .unwrap_err();
            assert!(is_out_of_memory(&err), "{err:#}");
            w.run(|e| {
                let _ = e.eval("globalThis.__hog = null;", "free.js");
                e.collect();
            })
            .unwrap();
            assert_collation_golden(&w);
        }
    }

    fn golden_items() -> String {
        let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
        golden["items"].to_string()
    }

    /// A job that panics fails with an error; the worker survives and keeps formatting.
    #[test]
    fn panicking_job_fails_alone_and_worker_keeps_working() {
        let Some(path) = require_citeproc_path() else { return };
        let w = V8Worker::spawn_with(&path, opts(None)).unwrap();
        let items = golden_items();
        let want = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        for _ in 0..2 {
            let err = w
                .run(|_| -> u32 { panic!("boom (expected by this test)") })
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

    /// A request that never ends is terminated at the time limit; the next request works.
    #[test]
    fn runaway_request_is_stopped_and_next_request_works() {
        let Some(path) = require_citeproc_path() else { return };
        // Legitimate requests get a limit no machine reaches (the first APA citation builds the
        // engine: seconds in a loaded debug run, and again after each stop clears the cache);
        // the runaway ones a short limit.
        let generous = Duration::from_secs(120);
        let limit = Duration::from_secs(3);
        let w = V8Worker::spawn_with(
            &path,
            V8Options {
                timeout: generous,
                ..V8Options::default()
            },
        )
        .unwrap();
        let items = golden_items();
        let want = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        w.set_timeout_for_test(limit);

        let t = Instant::now();
        let err = w.run(|e| e.eval("for (;;) {}", "loop.js")).unwrap().unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(worker_health::FailureKind::TimedOut),
            "{err:#}"
        );
        assert!(t.elapsed() < generous / 2, "{:?}", t.elapsed());

        w.run(|e| {
            e.eval(
                "globalThis.__saved = globalThis.__znFormatItems; \
                 globalThis.__znFormatItems = function() { for (;;) {} };",
                "patch.js",
            )
        })
        .unwrap()
        .unwrap();
        let t = Instant::now();
        let err = w.format_items(APA, LOCALE, &items, "both", "text").unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(worker_health::FailureKind::TimedOut),
            "{err:#}"
        );
        assert!(t.elapsed() < generous / 2, "{:?}", t.elapsed());
        w.run(|e| e.eval("globalThis.__znFormatItems = globalThis.__saved;", "restore.js"))
            .unwrap()
            .unwrap();
        w.set_timeout_for_test(generous);

        let got = w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        assert_eq!(got.bibliography, want.bibliography);
        assert!(w.is_alive());
    }

    /// A worker whose thread exited answers every request with an error instead of hanging.
    #[test]
    fn stopped_worker_answers_with_an_error() {
        let Some(path) = require_citeproc_path() else { return };
        let w = V8Worker::spawn_with(&path, opts(None)).unwrap();
        w.shut_down_for_test();
        let err = w.format_items(APA, LOCALE, "[]", "both", "text").unwrap_err();
        assert_eq!(
            worker_health::engine_failure(&err),
            Some(worker_health::FailureKind::Stopped),
            "{err:#}"
        );
    }

    /// Workers wanting different snapshots (and none) start at the same time: each must run
    /// (V8 allows one snapshot per process at a time, so later ones join the first).
    #[test]
    fn concurrent_workers_with_different_snapshots_all_work() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("concurrent");
        fs::create_dir_all(&dir).unwrap();
        let source = fs::read_to_string(&path).unwrap();
        let warm = vec![(APA.to_owned(), LOCALE.to_owned())];
        write_cache_snapshot(&dir, &source, &[]);
        write_cache_snapshot(&dir, &source, &warm);
        let options = [
            opts(None),
            opts(Some(dir.clone())),
            V8Options {
                cache_dir: Some(dir.clone()),
                warm,
                ..V8Options::default()
            },
        ];
        let handles: Vec<_> = (0..6)
            .map(|i| {
                let path = path.clone();
                let o = options[i % 3].clone();
                thread::spawn(move || {
                    for _ in 0..2 {
                        let w = V8Worker::spawn_with(&path, o.clone()).unwrap();
                        assert_collation_golden(&w);
                        assert_matches_golden(&w);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Timing only: `cargo test --release -p zn-cite-runtime --features v8 --lib v8_cold_start_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn v8_cold_start_timing() {
        let Some(path) = require_citeproc_path() else { return };
        let dir = temp_cache("timing");
        let items = {
            let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
            golden["items"].to_string()
        };
        let source = fs::read_to_string(&path).unwrap();
        let warm = vec![(APA.to_owned(), LOCALE.to_owned())];
        fs::create_dir_all(&dir).unwrap();
        let t = Instant::now();
        let n = write_cache_snapshot(&dir, &source, &[]);
        println!("snapshot create: {:.0} ms, {n} bytes", t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let n = write_cache_snapshot(&dir, &source, &warm);
        println!("snapshot+APA create: {:.0} ms, {n} bytes", t.elapsed().as_secs_f64() * 1e3);
        let first_run = temp_cache("timing-first");
        let t = Instant::now();
        let w = V8Worker::spawn_with(&path, opts(Some(first_run.clone()))).unwrap();
        w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
        println!(
            "first run ({:?}): first APA citation {:.1} ms",
            w.start_kind(),
            t.elapsed().as_secs_f64() * 1e3
        );
        drop(w);
        let _ = fs::remove_dir_all(&first_run);
        for round in 0..3 {
            for (label, o) in [
                ("source", opts(None)),
                ("snapshot", opts(Some(dir.clone()))),
                (
                    "snapshot+APA",
                    V8Options {
                        cache_dir: Some(dir.clone()),
                        warm: warm.clone(),
                        ..V8Options::default()
                    },
                ),
            ] {
                // Let the previous worker's isolate go, so this one picks its own snapshot.
                while census().live > 0 {
                    thread::sleep(Duration::from_millis(5));
                }
                let t = Instant::now();
                let w = V8Worker::spawn_with(&path, o).unwrap();
                let spawn = t.elapsed();
                w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
                let first = t.elapsed();
                let t2 = Instant::now();
                w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
                let warm_ms = t2.elapsed().as_secs_f64() * 1e3;
                let t3 = Instant::now();
                w.format_items(VANCOUVER, LOCALE, &items, "both", "text").unwrap();
                let vanc = t3.elapsed().as_secs_f64() * 1e3;
                w.run(|e| e.clear_engines()).unwrap();
                let t4 = Instant::now();
                w.format_items(APA, LOCALE, &items, "both", "text").unwrap();
                let rebuild = t4.elapsed().as_secs_f64() * 1e3;
                println!(
                    "round {round} {label:13} ({:?}): spawn {:.1} ms, first APA citation total {:.1} ms, warm {:.1} ms, \
                     Vancouver engine {vanc:.1} ms, APA engine rebuild {rebuild:.1} ms",
                    w.start_kind(),
                    spawn.as_secs_f64() * 1e3,
                    first.as_secs_f64() * 1e3,
                    warm_ms
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
