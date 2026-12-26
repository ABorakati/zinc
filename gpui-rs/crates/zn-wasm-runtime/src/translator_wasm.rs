//! Wasmtime 50 + Lumen `.wasm` translator sandbox host runtime.
//!
//! Replaces the legacy in-process JS runtime with a sandboxed WebAssembly module
//! (`assets/translator_guest.wasm.gz`) running Lumen inside Wasmtime 50:
//! - **Fresh `Store` per run**: each translator execution instantiates a fresh
//!   `wasmtime::Store` with a 64 MiB `StoreLimits` cap (`TRANSLATOR_QJS_MEMORY_LIMIT_BYTES`)
//!   and drops it on completion, reclaiming 100% of guest linear memory (zero cycle leaks).
//! - **One-shot subprocess `.cwasm` AOT cache**: on cache miss inside the desktop binary,
//!   spawns `current_exe --compile-translator-aot <in_wasm_gz> <out_cwasm>` so Cranelift's
//!   compilation RSS exits with the child process, then loads `.cwasm` via
//!   `Module::deserialize_file`. Test binaries fall back cleanly to in-process AOT caching.
//! - **Epoch interruption timeout**: a single lazily-spawned 5 ms ticker thread increments
//!   the engine epoch while a store exists, so infinite JS loops trap cleanly with `Trap::Interrupt`.
//! - **Host bridges (`zinc_host`)**: SSRF-guarded sync HTTP, native `html5ever` binary DOM
//!   parsing, depth-guarded `Zotero.loadTranslator` chaining, COinS KEV parsing, optional
//!   vendored Zotero utilities/RDF bundles, streaming item/choice/log/export hooks, and wall
//!   clock (`host_now_ms`).

#![cfg(not(target_arch = "wasm32"))]

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use wasmtime::{
    Caller, Config, Engine, Instance, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
};

use crate::epoch_clock::{EpochClock, Running};
use crate::translator_dom;
use crate::translator_js::{
    HttpSessionState, TRANSLATOR_QJS_MEMORY_LIMIT_BYTES, TranslatorChoice, TranslatorRunOptions,
    handle_sub_translate, host_http_request_json, read_translator_source_json,
};
use crate::translator_metadata::parse_context_object_kev;
use crate::translator_vendor;
use crate::translators::TranslatorCatalog;

/// Gzip-compressed `zn-translator-guest` WebAssembly binary (Lumen + precompiled Zotero prelude).
pub(crate) const TRANSLATOR_GUEST_WASM_GZ: &[u8] =
    include_bytes!("../assets/translator_guest.wasm.gz");

/// Epoch ticker cadence for Wasmtime wall-clock interruption.
const EPOCH_TICK_MS: u64 = 5;

/// Guest ABI payload tags matching `zn-translator-guest/src/lib.rs`.
const PAYLOAD_NONE: i32 = 0;
const PAYLOAD_SOURCE_JS: i32 = 1;
const PAYLOAD_LUMEN_SNAPSHOT: i32 = 2;

/// Guest ABI snapshot telemetry tags matching `zn-translator-guest/src/lib.rs`.
const SNAPSHOT_KIND_VENDOR_CORE: u32 = 1;
const SNAPSHOT_KIND_TRANSLATOR_BODY: u32 = 2;

/// Unique nonce for collision-free temp file names under parallel test runners.
static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Per-run host context attached to a fresh Wasmtime [`Store`].
pub(crate) struct TranslatorHostContext {
    pub allow_network: bool,
    pub public_only: bool,
    pub max_requests: usize,
    pub session: Arc<Mutex<HttpSessionState>>,
    pub sub_opts: TranslatorRunOptions,
    pub catalog: Option<TranslatorCatalog>,
    pub vendor_hint: Option<PathBuf>,
    pub vendor_core_source: Option<&'static str>,
    pub vendor_core_snapshot: Option<Vec<u8>>,
    pub translator_snapshot: Option<Vec<u8>>,
}

/// Store-local state owned by a single sandboxed translator execution.
struct TranslatorHostState {
    /// Time limits count while the store exists.
    _running: Running,
    limits: StoreLimits,
    ctx: Option<TranslatorHostContext>,
    emitted_items: Vec<Value>,
    emitted_choices: Vec<TranslatorChoice>,
    streamed_logs: Vec<String>,
    streamed_export: String,
    done_called: bool,
    done_type: Option<String>,
    used_vendor_snapshot: bool,
    used_translator_snapshot: bool,
}

impl TranslatorHostState {
    fn new(ctx: Option<TranslatorHostContext>, running: Running) -> Self {
        let limits = StoreLimitsBuilder::new()
            .memory_size(TRANSLATOR_QJS_MEMORY_LIMIT_BYTES)
            .instances(4)
            .build();
        Self {
            _running: running,
            limits,
            ctx,
            emitted_items: Vec::new(),
            emitted_choices: Vec::new(),
            streamed_logs: Vec::new(),
            streamed_export: String::new(),
            done_called: false,
            done_type: None,
            used_vendor_snapshot: false,
            used_translator_snapshot: false,
        }
    }
}

/// JSON payload returned by guest `__znCollectResult`.
#[derive(Debug, Deserialize)]
pub(crate) struct RawCollectedJsResult {
    pub detected_type: Option<String>,
    #[serde(default)]
    pub items: Vec<Value>,
    #[serde(default)]
    pub choices: Vec<TranslatorChoice>,
    #[serde(default)]
    pub export_output: String,
    #[serde(default)]
    pub logs: Vec<String>,
    pub error: Option<String>,
}

/// Outcome of a sandboxed WASM translator run.
pub(crate) struct WasmTranslatorOutcome {
    pub collected: RawCollectedJsResult,
    pub used_vendor_snapshot: bool,
    pub used_translator_snapshot: bool,
}

struct TranslatorWasmRuntime {
    engine: Engine,
    module: Module,
    linker: Linker<TranslatorHostState>,
    clock: EpochClock,
}

static TRANSLATOR_RUNTIME: OnceLock<Result<TranslatorWasmRuntime, String>> = OnceLock::new();

/// Constructs the Wasmtime [`Engine`] configuration shared between the runtime and the
/// `--compile-translator-aot` subprocess so `.cwasm` headers always match.
fn build_translator_engine() -> Result<Engine> {
    let mut cfg = Config::new();
    cfg.epoch_interruption(true);
    Engine::new(&cfg).map_err(|e| anyhow!("Wasmtime translator Engine::new failed: {e:#}"))
}

fn gunzip_bytes(gz: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = flate2::read::GzDecoder::new(gz);
    let mut out = Vec::with_capacity(gz.len().saturating_mul(3));
    decoder
        .read_to_end(&mut out)
        .context("failed to gunzip translator_guest.wasm.gz")?;
    Ok(out)
}

fn sha256_hex_prefix(bytes: &[u8], hex_chars: usize) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(hex_chars);
    for b in digest {
        if out.len() >= hex_chars {
            break;
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out.truncate(hex_chars);
    out
}

/// Returns the host-managed directory used for translator `.cwasm` AOT caches and `.lsnap` caches,
/// or `None` when disk caching is explicitly disabled (`ZN_TRANSLATOR_CACHE_DIR=off`).
pub(crate) fn translator_cache_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("ZN_TRANSLATOR_CACHE_DIR") {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("0")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return None;
        }
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if let Some(dir) = zn_base::util::platform_dirs::data_dir_override() {
        return Some(dir.join("zinc").join("translator-cache"));
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA")
        && !local_app_data.trim().is_empty()
    {
        return Some(
            PathBuf::from(local_app_data)
                .join("zinc")
                .join("translator-cache"),
        );
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("zinc").join("translator-cache"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        let base = if cfg!(target_os = "macos") {
            PathBuf::from(home).join("Library").join("Caches")
        } else {
            PathBuf::from(home).join(".cache")
        };
        return Some(base.join("zinc").join("translator-cache"));
    }
    Some(std::env::temp_dir().join("zinc-translator-cache"))
}

fn cwasm_cache_filename() -> String {
    let hash = sha256_hex_prefix(TRANSLATOR_GUEST_WASM_GZ, 20);
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    format!("translator-guest-{hash}-wt50-{os}-{arch}-v1.cwasm")
}

fn cwasm_cache_path() -> Option<PathBuf> {
    translator_cache_dir().map(|d| d.join(cwasm_cache_filename()))
}

fn atomic_write_file(dst: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create cache dir {}", parent.display()))?;
    }
    let pid = std::process::id();
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact");
    let tmp_path = dst.with_file_name(format!(".{file_name}.{pid}.{nonce}.tmp"));
    fs::write(&tmp_path, bytes)
        .with_context(|| format!("failed to write temp file {}", tmp_path.display()))?;
    if let Err(rename_err) = fs::rename(&tmp_path, dst) {
        if dst.is_file() {
            if let Err(rm_err) = fs::remove_file(&tmp_path) {
                log::debug!("cleanup temp cache {} failed: {rm_err}", tmp_path.display());
            }
            return Ok(());
        }
        if let Err(rm_err) = fs::remove_file(&tmp_path) {
            log::debug!("cleanup temp cache {} failed: {rm_err}", tmp_path.display());
        }
        return Err(rename_err)
            .with_context(|| format!("failed to atomically rename into {}", dst.display()));
    }
    Ok(())
}

/// CLI entrypoint (`zinc-gpui --compile-translator-aot <in_wasm_gz> <out_cwasm>`).
///
/// Decompresses `in_wasm_gz`, compiles the module to native machine code using the exact
/// Wasmtime engine configuration used by the translator sandbox, and atomically writes
/// `out_cwasm`. Running this in a short-lived child process keeps Cranelift's peak compilation
/// RSS completely out of the long-lived desktop process.
pub fn compile_translator_aot_file(in_wasm_gz: &Path, out_cwasm: &Path) -> Result<()> {
    let gz_bytes = fs::read(in_wasm_gz)
        .with_context(|| format!("failed to read input wasm.gz {}", in_wasm_gz.display()))?;
    let engine = build_translator_engine()?;
    compile_translator_aot_bytes(&engine, &gz_bytes, out_cwasm)
}

fn compile_translator_aot_bytes(engine: &Engine, gz_bytes: &[u8], out_cwasm: &Path) -> Result<()> {
    let wasm_bytes = gunzip_bytes(gz_bytes)?;
    let cwasm = engine
        .precompile_module(&wasm_bytes)
        .map_err(|e| anyhow!("Wasmtime precompile_module failed: {e:#}"))?;
    atomic_write_file(out_cwasm, &cwasm)
}

/// Returns `true` only when `exe` looks like the main desktop binary (`zinc-gpui` / `zinc`),
/// never a `cargo test` / `nextest` harness binary where `--compile-translator-aot` would be
/// rejected by `libtest`.
fn current_exe_supports_aot_subcommand(exe: &Path) -> bool {
    let Some(raw) = exe.to_str() else {
        return false;
    };
    let file_name = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(stem, "zinc-gpui" | "zinc")
}

fn try_subprocess_aot_compile(cwasm_path: &Path) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if !current_exe_supports_aot_subcommand(&exe) {
        return false;
    }
    let Some(parent) = cwasm_path.parent() else {
        return false;
    };
    if fs::create_dir_all(parent).is_err() {
        return false;
    }
    let pid = std::process::id();
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let in_tmp = parent.join(format!(".translator-guest-{pid}-{nonce}.wasm.gz.tmp"));
    if fs::write(&in_tmp, TRANSLATOR_GUEST_WASM_GZ).is_err() {
        return false;
    }
    let status = Command::new(&exe)
        .arg("--compile-translator-aot")
        .arg(&in_tmp)
        .arg(cwasm_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(rm_err) = fs::remove_file(&in_tmp) {
        log::debug!("cleanup temp wasm.gz {} failed: {rm_err}", in_tmp.display());
    }
    matches!(status, Ok(s) if s.success()) && cwasm_path.is_file()
}

fn deserialize_cached_module(engine: &Engine, cwasm_path: &Path) -> Option<Module> {
    if !cwasm_path.is_file() {
        return None;
    }
    // SAFETY: `cwasm_path` lives inside Zinc's host-managed cache directory and was generated
    // by `compile_translator_aot_file` / `Engine::precompile_module` for this binary; Wasmtime
    // verifies its internal format, target architecture, and engine configuration hash.
    unsafe { Module::deserialize_file(engine, cwasm_path) }.ok()
}

fn load_or_compile_translator_module(engine: &Engine) -> Result<Module> {
    if let Some(cwasm_path) = cwasm_cache_path() {
        // 1. Fast path: already compiled and cached on disk (~0.3 ms mmap deserialize).
        if let Some(module) = deserialize_cached_module(engine, &cwasm_path) {
            return Ok(module);
        }

        // 2. Cache miss in desktop binary: compile in a one-shot child process so Cranelift's
        //    arena memory is returned to the OS immediately on child exit.
        if try_subprocess_aot_compile(&cwasm_path)
            && let Some(module) = deserialize_cached_module(engine, &cwasm_path)
        {
            return Ok(module);
        }

        // 3. Fallback (unit tests or subprocess unavailable): compile in-process and cache.
        if compile_translator_aot_bytes(engine, TRANSLATOR_GUEST_WASM_GZ, &cwasm_path).is_ok()
            && let Some(module) = deserialize_cached_module(engine, &cwasm_path)
        {
            return Ok(module);
        }
    }

    // 4. Final fallback when disk cache is disabled or unwritable: compile in-memory.
    let wasm_bytes = gunzip_bytes(TRANSLATOR_GUEST_WASM_GZ)?;
    Module::new(engine, &wasm_bytes)
        .map_err(|e| anyhow!("Wasmtime Module::new for translator guest failed: {e:#}"))
}

fn read_guest_utf8(
    caller: &mut Caller<'_, TranslatorHostState>,
    ptr: u32,
    len: u32,
) -> Option<String> {
    let mem = caller.get_export("memory").and_then(|e| e.into_memory())?;
    let data = mem.data(&*caller);
    let start = ptr as usize;
    let end = start.checked_add(len as usize)?;
    if end > data.len() {
        return None;
    }
    Some(String::from_utf8_lossy(&data[start..end]).into_owned())
}

fn write_guest_allocated_bytes(
    caller: &mut Caller<'_, TranslatorHostState>,
    out_pair_ptr: u32,
    bytes: &[u8],
) -> Result<(), i32> {
    let alloc_fn = caller
        .get_export("alloc")
        .and_then(|e| e.into_func())
        .and_then(|f| f.typed::<u32, u32>(&*caller).ok())
        .ok_or(-3)?;
    let byte_len = u32::try_from(bytes.len()).map_err(|_| -4)?;
    let guest_ptr = alloc_fn.call(&mut *caller, byte_len).map_err(|_| -5)?;
    if guest_ptr == 0 {
        return Err(-6);
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or(-7)?;
    let data = mem.data_mut(&mut *caller);
    let dst_start = guest_ptr as usize;
    let dst_end = dst_start.checked_add(bytes.len()).ok_or(-8)?;
    if dst_end > data.len() {
        return Err(-8);
    }
    data[dst_start..dst_end].copy_from_slice(bytes);

    let pair_start = out_pair_ptr as usize;
    let pair_end = pair_start.checked_add(8).ok_or(-9)?;
    if pair_end > data.len() {
        return Err(-9);
    }
    data[pair_start..pair_start + 4].copy_from_slice(&guest_ptr.to_le_bytes());
    data[pair_start + 4..pair_end].copy_from_slice(&byte_len.to_le_bytes());
    Ok(())
}

fn make_translator_linker(engine: &Engine) -> Result<Linker<TranslatorHostState>> {
    let mut linker = Linker::<TranslatorHostState>::new(engine);

    // 1. SSRF-guarded sync HTTP bridge (GET / POST / headers / cookie jar / GET cache / budget).
    linker
        .func_wrap(
            "zinc_host",
            "host_http_request",
            |mut caller: Caller<'_, TranslatorHostState>,
             req_ptr: u32,
             req_len: u32,
             out_pair_ptr: u32|
             -> i32 {
                let Some(req_json) = read_guest_utf8(&mut caller, req_ptr, req_len) else {
                    return -2;
                };
                let resp_json = match caller.data().ctx.as_ref() {
                    Some(ctx) => host_http_request_json(
                        &req_json,
                        ctx.allow_network,
                        ctx.public_only,
                        ctx.max_requests,
                        &ctx.session,
                    ),
                    None => serde_json::json!({
                        "ok": false,
                        "status": 0,
                        "url": "",
                        "error": "no active translator host"
                    })
                    .to_string(),
                };
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, resp_json.as_bytes()) {
                    Ok(()) => 0,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_http_request: {e:#}"))?;

    // 2. Native html5ever DOM parser returning compact binary DomOpsIr.
    linker
        .func_wrap(
            "zinc_host",
            "host_parse_html_native",
            |mut caller: Caller<'_, TranslatorHostState>,
             html_ptr: u32,
             html_len: u32,
             out_pair_ptr: u32|
             -> i32 {
                let Some(html) = read_guest_utf8(&mut caller, html_ptr, html_len) else {
                    return -2;
                };
                let Some(encoded) = translator_dom::parse_html_to_binary_cached(&html) else {
                    return 0;
                };
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, &encoded) {
                    Ok(()) => 1,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_parse_html_native: {e:#}"))?;

    // 3. Depth-guarded sub-translator chaining (`Zotero.loadTranslator`).
    linker
        .func_wrap(
            "zinc_host",
            "host_sub_translate",
            |mut caller: Caller<'_, TranslatorHostState>,
             req_ptr: u32,
             req_len: u32,
             out_pair_ptr: u32|
             -> i32 {
                let Some(req_json) = read_guest_utf8(&mut caller, req_ptr, req_len) else {
                    return -2;
                };
                let sub_opts = caller.data().ctx.as_ref().map(|c| c.sub_opts.clone());
                let resp_json = match sub_opts {
                    Some(opts) => handle_sub_translate(&req_json, &opts),
                    None => serde_json::json!({
                        "ok": false,
                        "items": [],
                        "error": "no active translator host"
                    })
                    .to_string(),
                };
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, resp_json.as_bytes()) {
                    Ok(()) => 0,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_sub_translate: {e:#}"))?;

    // 4. Sub-translator source lookup for `getTranslatorObject`.
    linker
        .func_wrap(
            "zinc_host",
            "host_read_translator_source",
            |mut caller: Caller<'_, TranslatorHostState>,
             id_ptr: u32,
             id_len: u32,
             out_pair_ptr: u32|
             -> i32 {
                let Some(translator_id) = read_guest_utf8(&mut caller, id_ptr, id_len) else {
                    return -2;
                };
                let catalog = caller.data().ctx.as_ref().and_then(|c| c.catalog.clone());
                let resp_json = read_translator_source_json(catalog.as_ref(), &translator_id);
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, resp_json.as_bytes()) {
                    Ok(()) => 0,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_read_translator_source: {e:#}"))?;

    // 5. Pure-Rust OpenURL COinS KEV parser.
    linker
        .func_wrap(
            "zinc_host",
            "host_parse_context_object",
            |mut caller: Caller<'_, TranslatorHostState>,
             kev_ptr: u32,
             kev_len: u32,
             out_pair_ptr: u32|
             -> i32 {
                let Some(kev) = read_guest_utf8(&mut caller, kev_ptr, kev_len) else {
                    return -2;
                };
                let resp = match parse_context_object_kev(&kev) {
                    Some(v) => v.to_string(),
                    None => "null".to_owned(),
                };
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, resp.as_bytes()) {
                    Ok(()) => 0,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_parse_context_object: {e:#}"))?;

    // 6. Optional vendored Zotero utilities bundle (snapshot or JS source).
    linker
        .func_wrap(
            "zinc_host",
            "host_get_vendor_core",
            |mut caller: Caller<'_, TranslatorHostState>,
             prefer_snapshot: u32,
             out_pair_ptr: u32|
             -> i32 {
                let payload: Option<(i32, Vec<u8>)> = caller.data().ctx.as_ref().and_then(|ctx| {
                    if prefer_snapshot != 0
                        && let Some(snap) = ctx.vendor_core_snapshot.as_ref()
                    {
                        return Some((PAYLOAD_LUMEN_SNAPSHOT, snap.clone()));
                    }
                    ctx.vendor_core_source
                        .map(|src| (PAYLOAD_SOURCE_JS, src.as_bytes().to_vec()))
                });
                let Some((kind, bytes)) = payload else {
                    return PAYLOAD_NONE;
                };
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, &bytes) {
                    Ok(()) => kind,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_get_vendor_core: {e:#}"))?;

    // 7. Optional vendored AJAW RDF bundle (loaded lazily when an RDF translator runs).
    linker
        .func_wrap(
            "zinc_host",
            "host_get_vendor_rdf",
            |mut caller: Caller<'_, TranslatorHostState>, out_pair_ptr: u32| -> i32 {
                let hint = caller
                    .data()
                    .ctx
                    .as_ref()
                    .and_then(|c| c.vendor_hint.clone());
                let Some(rdf_js) = translator_vendor::vendor_rdf_bundle_js(hint.as_deref()) else {
                    return PAYLOAD_NONE;
                };
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, rdf_js.as_bytes()) {
                    Ok(()) => PAYLOAD_SOURCE_JS,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_get_vendor_rdf: {e:#}"))?;

    // 8. Optional precompiled Lumen AST snapshot for the current translator's scoped body.
    linker
        .func_wrap(
            "zinc_host",
            "host_get_translator_snapshot",
            |mut caller: Caller<'_, TranslatorHostState>, out_pair_ptr: u32| -> i32 {
                let snap = caller
                    .data()
                    .ctx
                    .as_ref()
                    .and_then(|c| c.translator_snapshot.clone());
                let Some(bytes) = snap else {
                    return PAYLOAD_NONE;
                };
                match write_guest_allocated_bytes(&mut caller, out_pair_ptr, &bytes) {
                    Ok(()) => PAYLOAD_LUMEN_SNAPSHOT,
                    Err(code) => code,
                }
            },
        )
        .map_err(|e| anyhow!("link host_get_translator_snapshot: {e:#}"))?;

    // 9. Snapshot load telemetry hook.
    linker
        .func_wrap(
            "zinc_host",
            "host_notify_snapshot_used",
            |mut caller: Caller<'_, TranslatorHostState>, kind: u32| match kind {
                SNAPSHOT_KIND_VENDOR_CORE => caller.data_mut().used_vendor_snapshot = true,
                SNAPSHOT_KIND_TRANSLATOR_BODY => {
                    caller.data_mut().used_translator_snapshot = true;
                }
                _ => {}
            },
        )
        .map_err(|e| anyhow!("link host_notify_snapshot_used: {e:#}"))?;

    // 10. Streaming Zotero.Item.complete() emission.
    linker
        .func_wrap(
            "zinc_host",
            "host_emit_item",
            |mut caller: Caller<'_, TranslatorHostState>, json_ptr: u32, json_len: u32| {
                if let Some(text) = read_guest_utf8(&mut caller, json_ptr, json_len)
                    && let Ok(val) = serde_json::from_str::<Value>(&text)
                {
                    caller.data_mut().emitted_items.push(val);
                }
            },
        )
        .map_err(|e| anyhow!("link host_emit_item: {e:#}"))?;

    // 11. Streaming Zotero.selectItems() choice emission.
    linker
        .func_wrap(
            "zinc_host",
            "host_emit_choice",
            |mut caller: Caller<'_, TranslatorHostState>,
             key_ptr: u32,
             key_len: u32,
             title_ptr: u32,
             title_len: u32| {
                let Some(key) = read_guest_utf8(&mut caller, key_ptr, key_len) else {
                    return;
                };
                let Some(title) = read_guest_utf8(&mut caller, title_ptr, title_len) else {
                    return;
                };
                caller
                    .data_mut()
                    .emitted_choices
                    .push(TranslatorChoice { key, title });
            },
        )
        .map_err(|e| anyhow!("link host_emit_choice: {e:#}"))?;

    // 12. Streaming Zotero.debug() / console.* logging.
    linker
        .func_wrap(
            "zinc_host",
            "host_log",
            |mut caller: Caller<'_, TranslatorHostState>, ptr: u32, len: u32| {
                if let Some(line) = read_guest_utf8(&mut caller, ptr, len) {
                    let logs = &mut caller.data_mut().streamed_logs;
                    if logs.len() < 200 {
                        logs.push(line);
                    }
                }
            },
        )
        .map_err(|e| anyhow!("link host_log: {e:#}"))?;

    // 13. Streaming Zotero.write() export output.
    linker
        .func_wrap(
            "zinc_host",
            "host_write_export",
            |mut caller: Caller<'_, TranslatorHostState>, ptr: u32, len: u32| {
                if let Some(chunk) = read_guest_utf8(&mut caller, ptr, len) {
                    caller.data_mut().streamed_export.push_str(&chunk);
                }
            },
        )
        .map_err(|e| anyhow!("link host_write_export: {e:#}"))?;

    // 14. Zotero.done() completion signal.
    linker
        .func_wrap(
            "zinc_host",
            "host_done",
            |mut caller: Caller<'_, TranslatorHostState>, type_ptr: u32, type_len: u32| {
                let val = read_guest_utf8(&mut caller, type_ptr, type_len).unwrap_or_default();
                let state = caller.data_mut();
                state.done_called = true;
                if !val.is_empty() && state.done_type.is_none() {
                    state.done_type = Some(val);
                }
            },
        )
        .map_err(|e| anyhow!("link host_done: {e:#}"))?;

    // 15. Wall-clock epoch milliseconds for Lumen's `Date.now()` / `Temporal.Now`.
    linker
        .func_wrap("zinc_host", "host_now_ms", || -> f64 {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0)
        })
        .map_err(|e| anyhow!("link host_now_ms: {e:#}"))?;

    Ok(linker)
}

fn runtime() -> Result<&'static TranslatorWasmRuntime> {
    let res =
        TRANSLATOR_RUNTIME.get_or_init(|| init_translator_runtime().map_err(|e| format!("{e:#}")));
    match res {
        Ok(rt) => Ok(rt),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

fn init_translator_runtime() -> Result<TranslatorWasmRuntime> {
    let engine = build_translator_engine()?;
    let module = load_or_compile_translator_module(&engine)?;
    let linker = make_translator_linker(&engine)?;

    // Makes `Store::set_epoch_deadline` enforce wall-clock timeouts on every run.
    let ticking = engine.clone();
    let clock = EpochClock::start(
        "zn-translator-epoch",
        Duration::from_millis(EPOCH_TICK_MS),
        move || ticking.increment_epoch(),
    )
    .context("failed to spawn translator epoch ticker thread")?;

    Ok(TranslatorWasmRuntime {
        engine,
        module,
        linker,
        clock,
    })
}

fn timeout_to_epoch_ticks(timeout: Duration) -> u64 {
    let ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    ms.div_ceil(EPOCH_TICK_MS).max(1)
}

fn new_fresh_store(
    rt: &TranslatorWasmRuntime,
    host_ctx: Option<TranslatorHostContext>,
    timeout: Duration,
) -> Result<(Store<TranslatorHostState>, Instance)> {
    let mut store = Store::new(&rt.engine, TranslatorHostState::new(host_ctx, rt.clock.running()));
    store.limiter(|s| &mut s.limits);
    store.set_epoch_deadline(timeout_to_epoch_ticks(timeout));
    let instance = rt
        .linker
        .instantiate(&mut store, &rt.module)
        .map_err(|e| anyhow!("failed to instantiate translator guest module: {e:#}"))?;
    Ok((store, instance))
}

fn invoke_bytes_export(
    store: &mut Store<TranslatorHostState>,
    instance: &Instance,
    export_name: &str,
    input: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>> {
    let memory = instance
        .get_memory(&mut *store, "memory")
        .ok_or_else(|| anyhow!("translator guest missing memory export"))?;
    let alloc = instance
        .get_typed_func::<u32, u32>(&mut *store, "alloc")
        .map_err(|e| anyhow!("translator guest missing alloc export: {e:#}"))?;
    let dealloc = instance
        .get_typed_func::<(u32, u32), ()>(&mut *store, "dealloc")
        .map_err(|e| anyhow!("translator guest missing dealloc export: {e:#}"))?;
    let entry = instance
        .get_typed_func::<(u32, u32), u64>(&mut *store, export_name)
        .map_err(|e| anyhow!("translator guest missing {export_name} export: {e:#}"))?;

    let in_len = u32::try_from(input.len())
        .map_err(|_| anyhow!("translator input exceeds 4 GiB WASM address space"))?;
    let in_ptr = alloc
        .call(&mut *store, in_len)
        .map_err(|e| map_wasm_call_error(e, timeout))?;
    if in_ptr == 0 {
        return Err(anyhow!(
            "translator guest failed to allocate {in_len} bytes"
        ));
    }
    if !input.is_empty() {
        memory
            .write(&mut *store, in_ptr as usize, input)
            .map_err(|e| anyhow!("failed writing input into translator guest memory: {e:#}"))?;
    }

    let packed = entry
        .call(&mut *store, (in_ptr, in_len))
        .map_err(|e| map_wasm_call_error(e, timeout))?;
    let _ = dealloc.call(&mut *store, (in_ptr, in_len));

    let out_ptr = (packed >> 32) as u32;
    let out_len = (packed & 0xffff_ffff) as u32;
    if out_ptr == 0 && out_len > 0 {
        return Err(anyhow!("translator guest returned null output pointer"));
    }
    let mut out_bytes = vec![0u8; out_len as usize];
    if out_len > 0 {
        memory
            .read(&mut *store, out_ptr as usize, &mut out_bytes)
            .map_err(|e| anyhow!("failed reading output from translator guest memory: {e:#}"))?;
        let _ = dealloc.call(&mut *store, (out_ptr, out_len));
    }
    Ok(out_bytes)
}

fn map_wasm_call_error(err: wasmtime::Error, timeout: Duration) -> anyhow::Error {
    if err.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
        anyhow!(
            "translator execution timed out after {} ms",
            timeout.as_millis()
        )
    } else {
        anyhow!("translator sandbox trapped: {err:#}")
    }
}

/// Runs a full translator request (`web` / `import` / `export` / `search`) inside a fresh
/// Wasmtime `Store` + fresh Lumen VM, reclaiming 100% of linear memory when the store drops.
pub(crate) fn execute_translator_request(
    req_json: &str,
    host_ctx: TranslatorHostContext,
    timeout: Duration,
) -> Result<WasmTranslatorOutcome> {
    let rt = runtime()?;
    let (mut store, instance) = new_fresh_store(rt, Some(host_ctx), timeout)?;
    let out_bytes = invoke_bytes_export(
        &mut store,
        &instance,
        "run_translator",
        req_json.as_bytes(),
        timeout,
    )?;

    let mut collected: RawCollectedJsResult =
        serde_json::from_slice(&out_bytes).with_context(|| {
            format!(
                "invalid JSON from translator guest: {}",
                String::from_utf8_lossy(&out_bytes)
            )
        })?;
    let state = store.data_mut();
    if collected.items.is_empty() && !state.emitted_items.is_empty() {
        collected.items = std::mem::take(&mut state.emitted_items);
    }
    if collected.choices.is_empty() && !state.emitted_choices.is_empty() {
        collected.choices = std::mem::take(&mut state.emitted_choices);
    }
    if collected.logs.is_empty() && !state.streamed_logs.is_empty() {
        collected.logs = std::mem::take(&mut state.streamed_logs);
    }
    if collected.export_output.is_empty() && !state.streamed_export.is_empty() {
        collected.export_output = std::mem::take(&mut state.streamed_export);
    }
    if collected.detected_type.is_none() && state.done_called {
        collected.detected_type = state.done_type.take();
    }
    let used_vendor_snapshot = state.used_vendor_snapshot;
    let used_translator_snapshot = state.used_translator_snapshot;
    // Store drops here, immediately freeing 100% of guest linear memory.
    drop(store);

    Ok(WasmTranslatorOutcome {
        collected,
        used_vendor_snapshot,
        used_translator_snapshot,
    })
}

/// Compiles JavaScript source into a Lumen AST snapshot blob via the WASM guest.
pub(crate) fn compile_lumen_snapshot(source: &str) -> Result<Vec<u8>> {
    let rt = runtime()?;
    let timeout = Duration::from_secs(15);
    let (mut store, instance) = new_fresh_store(rt, None, timeout)?;
    let out = invoke_bytes_export(
        &mut store,
        &instance,
        "compile_snapshot",
        source.as_bytes(),
        timeout,
    )?;
    let Some((&tag, payload)) = out.split_first() else {
        return Err(anyhow!("compile_snapshot returned empty buffer"));
    };
    if tag == 1 {
        Ok(payload.to_vec())
    } else {
        Err(anyhow!(
            "Lumen snapshot parse error: {}",
            String::from_utf8_lossy(payload)
        ))
    }
}

/// Evaluates raw JavaScript inside a fresh sandboxed VM with the Zotero prelude and host clock.
#[cfg(test)]
pub(crate) fn eval_raw_js_with_timeout(
    script: &str,
    host_ctx: Option<TranslatorHostContext>,
    timeout: Duration,
) -> Result<Value> {
    let rt = runtime()?;
    let (mut store, instance) = new_fresh_store(rt, host_ctx, timeout)?;
    let out = invoke_bytes_export(
        &mut store,
        &instance,
        "eval_raw",
        script.as_bytes(),
        timeout,
    )?;
    serde_json::from_slice(&out).context("parse eval_raw JSON")
}

/// Evaluates a precompiled Lumen AST snapshot followed by `probe` in a fresh sandboxed VM.
#[cfg(test)]
pub(crate) fn eval_snapshot_with_probe(snapshot: &[u8], probe: &str) -> Result<Value> {
    let rt = runtime()?;
    let timeout = Duration::from_secs(10);
    let (mut store, instance) = new_fresh_store(rt, None, timeout)?;

    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(|| anyhow!("missing memory export"))?;
    let alloc = instance
        .get_typed_func::<u32, u32>(&mut store, "alloc")
        .map_err(|e| anyhow!("missing alloc: {e:#}"))?;
    let dealloc = instance
        .get_typed_func::<(u32, u32), ()>(&mut store, "dealloc")
        .map_err(|e| anyhow!("missing dealloc: {e:#}"))?;
    let entry = instance
        .get_typed_func::<(u32, u32, u32, u32), u64>(&mut store, "eval_snapshot_raw")
        .map_err(|e| anyhow!("missing eval_snapshot_raw: {e:#}"))?;

    let snap_len = u32::try_from(snapshot.len())?;
    let snap_ptr = alloc
        .call(&mut store, snap_len)
        .map_err(|e| map_wasm_call_error(e, timeout))?;
    if !snapshot.is_empty() {
        memory
            .write(&mut store, snap_ptr as usize, snapshot)
            .map_err(|e| anyhow!("write snapshot: {e:#}"))?;
    }

    let probe_bytes = probe.as_bytes();
    let probe_len = u32::try_from(probe_bytes.len())?;
    let probe_ptr = alloc
        .call(&mut store, probe_len)
        .map_err(|e| map_wasm_call_error(e, timeout))?;
    if !probe_bytes.is_empty() {
        memory
            .write(&mut store, probe_ptr as usize, probe_bytes)
            .map_err(|e| anyhow!("write probe: {e:#}"))?;
    }

    let packed = entry
        .call(&mut store, (snap_ptr, snap_len, probe_ptr, probe_len))
        .map_err(|e| map_wasm_call_error(e, timeout))?;
    let _ = dealloc.call(&mut store, (snap_ptr, snap_len));
    let _ = dealloc.call(&mut store, (probe_ptr, probe_len));

    let out_ptr = (packed >> 32) as u32;
    let out_len = (packed & 0xffff_ffff) as u32;
    let mut out_bytes = vec![0u8; out_len as usize];
    if out_len > 0 {
        memory
            .read(&mut store, out_ptr as usize, &mut out_bytes)
            .map_err(|e| anyhow!("read output: {e:#}"))?;
        let _ = dealloc.call(&mut store, (out_ptr, out_len));
    }
    serde_json::from_slice(&out_bytes).context("parse eval_snapshot_raw JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_clock_and_clean_globals_are_installed() {
        let res = eval_raw_js_with_timeout(
            r#"JSON.stringify({
                hasDollar262: typeof globalThis.$262 !== "undefined",
                dateNowValid: Date.now() > 1700000000000,
                hasZotero: typeof Zotero === "object" && typeof ZU === "object",
                hasDomParser: typeof DOMParser === "function",
                hasTextEncoder: typeof TextEncoder === "function",
                hasUrl: typeof URL === "function"
            })"#,
            None,
            Duration::from_secs(15),
        )
        .expect("raw eval should succeed");

        assert_eq!(res["ok"], Value::Bool(true), "raw eval failed: {res}");
        let probe: Value =
            serde_json::from_str(res["value"].as_str().unwrap_or("{}")).expect("valid probe JSON");
        assert_eq!(
            probe["hasDollar262"],
            Value::Bool(false),
            "$262 must be deleted"
        );
        assert_eq!(
            probe["dateNowValid"],
            Value::Bool(true),
            "host clock must power Date.now()"
        );
        assert_eq!(probe["hasZotero"], Value::Bool(true));
        assert_eq!(probe["hasDomParser"], Value::Bool(true));
        assert_eq!(probe["hasTextEncoder"], Value::Bool(true));
        assert_eq!(probe["hasUrl"], Value::Bool(true));
    }

    #[test]
    fn infinite_loop_traps_via_epoch_interruption_and_engine_stays_healthy() {
        let err = eval_raw_js_with_timeout("while (true) {}", None, Duration::from_millis(50))
            .expect_err("infinite loop must time out via Wasmtime epoch interruption");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("timed out"),
            "expected timeout error, got: {msg}"
        );

        // Subsequent fresh Store on the same Engine/Module remains completely healthy.
        let ok = eval_raw_js_with_timeout("21 + 21", None, Duration::from_secs(15))
            .expect("post-timeout eval should succeed");
        assert_eq!(ok["ok"], Value::Bool(true));
        assert_eq!(ok["value"], "42");
    }

    #[test]
    fn memory_bomb_hits_store_limits_and_engine_recovers() {
        let res = eval_raw_js_with_timeout(
            "new ArrayBuffer(80 * 1024 * 1024).byteLength",
            None,
            Duration::from_secs(15),
        );
        // Either trapped by Wasmtime's 64 MiB StoreLimits or rejected as a JS RangeError.
        match res {
            Err(_) => {}
            Ok(val) => assert_eq!(val["ok"], Value::Bool(false), "80 MiB allocation must fail"),
        }

        let ok = eval_raw_js_with_timeout("'alive'", None, Duration::from_secs(15))
            .expect("post-OOM eval should succeed");
        assert_eq!(ok["ok"], Value::Bool(true));
        assert_eq!(ok["value"], "alive");
    }

    #[test]
    fn text_encoder_and_arraybuffer_handle_buffers_above_max_array_op_len() {
        // Fix #3: TextEncoder uses ArrayBuffer directly (immune to Lumen's 1 << 20 array op cap).
        // Pure-JS UTF-8 encoding of 1.1M chars inside the WASM guest takes ~1-6s under parallel
        // CI load, so give it generous wall-clock headroom beyond 5s.
        let res = eval_raw_js_with_timeout(
            r#"
            (function() {
                var big = "a".repeat(1100000);
                var enc = new TextEncoder().encode(big);
                return String(enc.byteLength) + ":" + String(enc[0]) + ":" + String(enc[enc.length - 1]);
            })()
            "#,
            None,
            Duration::from_secs(30),
        )
        .expect("large TextEncoder encode should succeed");
        assert_eq!(res["ok"], Value::Bool(true), "large encode failed: {res}");
        assert_eq!(res["value"], "1100000:97:97");
    }

    #[test]
    fn compile_translator_aot_file_produces_deserializable_cwasm() {
        let dir = std::env::temp_dir().join(format!(
            "zn-aot-test-{}-{}",
            std::process::id(),
            TMP_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let in_gz = dir.join("guest.wasm.gz");
        let out_cwasm = dir.join("guest.cwasm");
        fs::write(&in_gz, TRANSLATOR_GUEST_WASM_GZ).unwrap();

        compile_translator_aot_file(&in_gz, &out_cwasm).expect("AOT compile should succeed");
        assert!(out_cwasm.is_file());
        assert!(fs::metadata(&out_cwasm).unwrap().len() > 0);

        let engine = build_translator_engine().unwrap();
        assert!(
            deserialize_cached_module(&engine, &out_cwasm).is_some(),
            "compiled .cwasm must deserialize cleanly"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn current_exe_aot_subcommand_detection_excludes_test_harnesses() {
        assert!(current_exe_supports_aot_subcommand(Path::new(
            "/usr/bin/zinc-gpui"
        )));
        assert!(current_exe_supports_aot_subcommand(Path::new(
            r"C:\Program Files\Zinc\zinc-gpui.exe"
        )));
        assert!(current_exe_supports_aot_subcommand(Path::new(
            "/Applications/Zinc.app/Contents/MacOS/zinc"
        )));
        assert!(!current_exe_supports_aot_subcommand(Path::new(
            "/target/debug/deps/zn_wasm_runtime-abcdef0123456789"
        )));
        assert!(!current_exe_supports_aot_subcommand(Path::new(
            "/target/debug/deps/translator_engine-123456"
        )));
    }
}
