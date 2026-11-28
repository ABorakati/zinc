//! Wasmtime 50.0.3 sandbox engine with fuel metering, epoch interruption,
//! memory limits (`StoreLimitsBuilder`), `.cwasm` AOT precompilation disk cache,
//! host policy enforcement, and Wizer-preinitialized QuickJS translator execution.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasmtime::component::Component;
use wasmtime::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

use crate::io_bridge::import_text_auto;
use crate::translators::TranslatorMeta;

/// Default hard linear-memory limit per sandboxed Wasm store (64 MiB).
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// Default fuel budget per untrusted translator / plugin invocation.
pub const DEFAULT_FUEL_LIMIT: u64 = 10_000_000;

/// Kind of WebAssembly binary detected from its 8-byte header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WasmArtifactKind {
    Module,
    Component,
}

/// Metadata produced when precompiling a `.wasm` binary to an on-disk `.cwasm` artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrecompileArtifact {
    pub kind: WasmArtifactKind,
    pub cache_path: PathBuf,
    pub size_bytes: usize,
}

/// Execution policy enforced on every sandboxed Wasmtime `Store`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub fuel_limit: u64,
    pub memory_limit_bytes: usize,
    pub table_elements_limit: usize,
    pub max_instances: usize,
    pub max_tables: usize,
    pub max_memories: usize,
    pub allow_network: bool,
    /// Allowed host rules using `zn-plugin-sup` `permissions.net.hosts` syntax.
    pub allowed_hosts: Vec<String>,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            fuel_limit: DEFAULT_FUEL_LIMIT,
            memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
            table_elements_limit: 100_000,
            max_instances: 32,
            max_tables: 16,
            max_memories: 8,
            allow_network: false,
            allowed_hosts: Vec::new(),
        }
    }
}

/// Store-local state attached to every Wasmtime `Store<SandboxState>`.
pub struct SandboxState {
    pub limits: StoreLimits,
    pub policy: SandboxPolicy,
    pub logs: Vec<String>,
}

impl SandboxState {
    pub fn from_policy(policy: SandboxPolicy) -> Self {
        let limits = StoreLimitsBuilder::new()
            .memory_size(policy.memory_limit_bytes)
            .table_elements(policy.table_elements_limit)
            .instances(policy.max_instances)
            .tables(policy.max_tables)
            .memories(policy.max_memories)
            .build();
        Self {
            limits,
            policy,
            logs: Vec::new(),
        }
    }
}

/// Result of running a translator inside the sandboxed Wasmtime runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslatorExecResult {
    pub translator_id: String,
    pub items: Vec<Value>,
    pub fuel_consumed: u64,
    pub used_wasm_runtime: bool,
}

/// Wasmtime 50.0.3 sandbox engine configured for safe untrusted Wasm execution and AOT caching.
#[derive(Clone)]
pub struct WasmSandboxEngine {
    engine: Engine,
    policy: SandboxPolicy,
}

impl std::fmt::Debug for WasmSandboxEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmSandboxEngine")
            .field("policy", &self.policy)
            .finish()
    }
}

impl WasmSandboxEngine {
    /// Creates a new Wasmtime 50.0.3 engine with:
    /// - `consume_fuel(true)`
    /// - `epoch_interruption(true)`
    /// - `wasm_component_model(true)`
    /// - Cranelift `parallel_compilation(true)`
    /// and default 64 MiB memory / 10M fuel limits.
    pub fn new() -> Result<Self> {
        Self::with_policy(SandboxPolicy::default())
    }

    /// Creates a new Wasmtime engine with an explicit [`SandboxPolicy`].
    pub fn with_policy(policy: SandboxPolicy) -> Result<Self> {
        let mut config = Config::new();
        config.consume_fuel(true);
        config.epoch_interruption(true);
        config.wasm_component_model(true);
        config.parallel_compilation(true);

        let engine = Engine::new(&config)
            .map_err(|e| anyhow::anyhow!("failed to initialize Wasmtime engine: {e:#}"))?;
        Ok(Self { engine, policy })
    }

    /// Returns a reference to the underlying `wasmtime::Engine`.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Returns the active sandbox policy.
    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    /// Increments the engine epoch (used to interrupt long-running guest execution).
    pub fn increment_epoch(&self) {
        self.engine.increment_epoch();
    }

    /// Creates a new Wasmtime [`Store`] configured with `StoreLimitsBuilder` memory/table/instance
    /// caps, fuel budget, and epoch deadline.
    pub fn new_store(&self) -> Result<Store<SandboxState>> {
        self.new_store_with_policy(self.policy.clone())
    }

    /// Creates a new Wasmtime [`Store`] with a custom per-call policy.
    pub fn new_store_with_policy(&self, policy: SandboxPolicy) -> Result<Store<SandboxState>> {
        let fuel = policy.fuel_limit;
        let state = SandboxState::from_policy(policy);
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(fuel)
            .map_err(|e| anyhow::anyhow!("failed to set store fuel: {e:#}"))?;
        store.set_epoch_deadline(1);
        Ok(store)
    }

    /// Enforces network host policy using `zn_plugin_sup::match_net_host`.
    pub fn check_host_access(&self, url: &str) -> Result<()> {
        if !self.policy.allow_network {
            bail!("sandbox policy forbids outbound network access to {url}");
        }
        let matched = zn_plugin_sup::match_net_host(&self.policy.allowed_hosts, url)
            .ok_or_else(|| anyhow::anyhow!("sandbox policy denied host for URL: {url}"))?;
        if matched.private_host {
            log::warn!(
                "sandbox policy permitted explicit private host rule '{}' for {}",
                matched.entry,
                url
            );
        }
        Ok(())
    }

    /// Detects whether `wasm_bytes` is a Wasm Component (`layer = 0x01`) or Core Module (`layer = 0x00`).
    pub fn detect_wasm_kind(wasm_bytes: &[u8]) -> Result<WasmArtifactKind> {
        if wasm_bytes.len() < 8 || &wasm_bytes[0..4] != b"\0asm" {
            bail!("invalid WebAssembly binary: missing \\0asm magic header");
        }
        // Component model binary header: `\0asm` + version `0x0d 0x00` + layer `0x01 0x00`.
        if wasm_bytes[6] == 0x01 && wasm_bytes[7] == 0x00 {
            Ok(WasmArtifactKind::Component)
        } else {
            Ok(WasmArtifactKind::Module)
        }
    }

    /// AOT-precompiles a core module or component binary to native code and writes it to `cache_path`.
    pub fn precompile_and_cache(
        &self,
        wasm_bytes: &[u8],
        cache_path: &Path,
    ) -> Result<PrecompileArtifact> {
        let kind = Self::detect_wasm_kind(wasm_bytes)?;
        let cwasm = match kind {
            WasmArtifactKind::Component => self
                .engine
                .precompile_component(wasm_bytes)
                .map_err(|e| anyhow::anyhow!("precompile_component failed: {e:#}"))?,
            WasmArtifactKind::Module => self
                .engine
                .precompile_module(wasm_bytes)
                .map_err(|e| anyhow::anyhow!("precompile_module failed: {e:#}"))?,
        };

        if let Some(parent) = cache_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create .cwasm cache directory {}", parent.display())
                })?;
            }
        }

        // Atomic write via sibling temporary file to prevent truncated `.cwasm` artifacts.
        let tmp_path = cache_path.with_extension("cwasm.tmp");
        fs::write(&tmp_path, &cwasm)
            .with_context(|| format!("failed to write temp cache {}", tmp_path.display()))?;
        if cache_path.exists() {
            let _ = fs::remove_file(cache_path);
        }
        fs::rename(&tmp_path, cache_path)
            .or_else(|_| fs::write(cache_path, &cwasm))
            .with_context(|| format!("failed to persist .cwasm cache {}", cache_path.display()))?;

        Ok(PrecompileArtifact {
            kind,
            cache_path: cache_path.to_path_buf(),
            size_bytes: cwasm.len(),
        })
    }

    /// Safely deserializes a host-managed precompiled `.cwasm` core [`Module`] from disk.
    ///
    /// Only pass cache paths created by [`Self::precompile_and_cache`] under a host-managed
    /// directory — never untrusted files supplied directly by a plugin package.
    pub fn deserialize_module_file(&self, cache_path: &Path) -> Result<Module> {
        validate_cache_file(cache_path)?;
        // SAFETY: Caller supplies a host-managed `.cwasm` file produced by `precompile_and_cache`
        // for this engine; Wasmtime validates its internal metadata & compatibility hash.
        unsafe { Module::deserialize_file(&self.engine, cache_path) }
            .map_err(|e| anyhow::anyhow!("failed to deserialize module {}: {e:#}", cache_path.display()))
    }

    /// Safely deserializes a host-managed precompiled `.cwasm` [`Component`] from disk.
    pub fn deserialize_component_file(&self, cache_path: &Path) -> Result<Component> {
        validate_cache_file(cache_path)?;
        // SAFETY: Caller supplies a host-managed `.cwasm` file produced by `precompile_and_cache`
        // for this engine; Wasmtime validates its internal metadata & compatibility hash.
        unsafe { Component::deserialize_file(&self.engine, cache_path) }.map_err(|e| {
            anyhow::anyhow!(
                "failed to deserialize component {}: {e:#}",
                cache_path.display()
            )
        })
    }

    /// Loads a core [`Module`] from `cache_path` if fresh & valid, otherwise precompiles `wasm_path`
    /// into `cache_path` and loads it.
    pub fn load_module_cached(&self, wasm_path: &Path, cache_path: &Path) -> Result<Module> {
        if is_cache_fresh(wasm_path, cache_path) {
            if let Ok(module) = self.deserialize_module_file(cache_path) {
                return Ok(module);
            }
        }
        let bytes = fs::read(wasm_path)
            .with_context(|| format!("failed to read wasm module {}", wasm_path.display()))?;
        let _ = self.precompile_and_cache(&bytes, cache_path);
        if cache_path.is_file() {
            if let Ok(module) = self.deserialize_module_file(cache_path) {
                return Ok(module);
            }
        }
        Module::new(&self.engine, &bytes)
            .map_err(|e| anyhow::anyhow!("failed to compile wasm module {}: {e:#}", wasm_path.display()))
    }

    /// Loads a [`Component`] from `cache_path` if fresh & valid, otherwise precompiles `wasm_path`
    /// into `cache_path` and loads it.
    pub fn load_component_cached(&self, wasm_path: &Path, cache_path: &Path) -> Result<Component> {
        if is_cache_fresh(wasm_path, cache_path) {
            if let Ok(comp) = self.deserialize_component_file(cache_path) {
                return Ok(comp);
            }
        }
        let bytes = fs::read(wasm_path)
            .with_context(|| format!("failed to read wasm component {}", wasm_path.display()))?;
        let _ = self.precompile_and_cache(&bytes, cache_path);
        if cache_path.is_file() {
            if let Ok(comp) = self.deserialize_component_file(cache_path) {
                return Ok(comp);
            }
        }
        Component::new(&self.engine, &bytes).map_err(|e| {
            anyhow::anyhow!(
                "failed to compile wasm component {}: {e:#}",
                wasm_path.display()
            )
        })
    }

    /// Executes an exported `(i32, i32) -> i32` or `() -> i32` function in a core Wasm module
    /// under hard fuel and memory limits, returning `(result, fuel_consumed)`.
    pub fn run_core_i32_fn(
        &self,
        module: &Module,
        export_name: &str,
        args: &[i32],
    ) -> Result<(i32, u64)> {
        let mut store = self.new_store()?;
        let initial_fuel = store.get_fuel().unwrap_or(self.policy.fuel_limit);
        let linker = Linker::new(&self.engine);
        let instance = linker
            .instantiate(&mut store, module)
            .map_err(|e| anyhow::anyhow!("failed to instantiate core module: {e:#}"))?;

        let result = match args {
            [] => {
                let func = instance
                    .get_typed_func::<(), i32>(&mut store, export_name)
                    .map_err(|e| anyhow::anyhow!("missing export '{export_name}() -> i32': {e:#}"))?;
                func.call(&mut store, ())
            }
            [a] => {
                let func = instance
                    .get_typed_func::<i32, i32>(&mut store, export_name)
                    .map_err(|e| {
                        anyhow::anyhow!("missing export '{export_name}(i32) -> i32': {e:#}")
                    })?;
                func.call(&mut store, *a)
            }
            [a, b] => {
                let func = instance
                    .get_typed_func::<(i32, i32), i32>(&mut store, export_name)
                    .map_err(|e| {
                        anyhow::anyhow!("missing export '{export_name}(i32, i32) -> i32': {e:#}")
                    })?;
                func.call(&mut store, (*a, *b))
            }
            _ => bail!("run_core_i32_fn supports 0..=2 i32 arguments"),
        }
        .map_err(|e| anyhow::anyhow!("wasm execution trapped: {e:#}"))?;

        let remaining_fuel = store.get_fuel().unwrap_or(0);
        Ok((result, initial_fuel.saturating_sub(remaining_fuel)))
    }

    /// Locates a Wizer-preinitialized QuickJS Wasm translator module if installed
    /// (`ZN_TRANSLATOR_WASM` or `vendor/translator-qjs.wasm`).
    pub fn find_translator_wasm() -> Option<PathBuf> {
        if let Ok(env_path) = std::env::var("ZN_TRANSLATOR_WASM") {
            let p = PathBuf::from(env_path.trim());
            if p.is_file() {
                return Some(p);
            }
        }
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("vendor").join("translator-qjs.wasm"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("vendor").join("translator-qjs.wasm"));
            candidates.push(cwd.join("core").join("vendor").join("translator-qjs.wasm"));
            if let Some(p1) = cwd.parent() {
                candidates.push(p1.join("vendor").join("translator-qjs.wasm"));
                candidates.push(p1.join("core").join("vendor").join("translator-qjs.wasm"));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    /// Returns `true` if a Wizer QuickJS translator `.wasm` module is available on disk.
    pub fn has_translator_wasm(&self) -> bool {
        Self::find_translator_wasm().is_some()
    }

    /// Executes an untrusted Zotero translator under Wasmtime fuel + 64 MiB memory limits.
    ///
    /// - If a Wizer-preinitialized QuickJS Wasm binary (`ZN_TRANSLATOR_WASM` /
    ///   `vendor/translator-qjs.wasm`) is present, loads it via the `.cwasm` AOT cache and
    ///   executes the translator script inside a fuel- and memory-limited store using the
    ///   linear-memory JSON ABI (`alloc`, `translate_json` / `eval_translator`, `memory`).
    /// - For import translators when no QuickJS `.wasm` binary is installed, automatically uses
    ///   the pure-Rust fast-path [`import_text_auto`].
    pub fn run_translator_js(
        &self,
        translator: &TranslatorMeta,
        url: &str,
        document_or_input: &str,
    ) -> Result<TranslatorExecResult> {
        if !url.trim().is_empty() && self.policy.allow_network {
            self.check_host_access(url)?;
        }

        if let Some(wasm_path) = Self::find_translator_wasm() {
            let source = fs::read_to_string(&translator.path).with_context(|| {
                format!(
                    "failed to read translator source {}",
                    translator.path.display()
                )
            })?;
            let cache_path = default_cwasm_cache_dir().join("translator-qjs.cwasm");
            let module = self.load_module_cached(&wasm_path, &cache_path)?;
            let payload = json!({
                "translatorID": translator.translator_id,
                "label": translator.label,
                "url": url,
                "source": source,
                "input": document_or_input,
            })
            .to_string();

            let (out_json, fuel_consumed) = self.invoke_qjs_translator_abi(&module, &payload)?;
            let parsed: Value = serde_json::from_str(&out_json)
                .context("QuickJS translator Wasm module returned invalid JSON")?;
            let items = parsed
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .or_else(|| parsed.as_array().cloned())
                .unwrap_or_default();

            return Ok(TranslatorExecResult {
                translator_id: translator.translator_id.clone(),
                items,
                fuel_consumed,
                used_wasm_runtime: true,
            });
        }

        // Fast-path fallback for import translators when QuickJS Wasm binary is absent.
        if translator.is_import() {
            let items = import_text_auto(document_or_input)?;
            return Ok(TranslatorExecResult {
                translator_id: translator.translator_id.clone(),
                items,
                fuel_consumed: 0,
                used_wasm_runtime: false,
            });
        }

        bail!(
            "Wizer QuickJS translator module not found (set ZN_TRANSLATOR_WASM or place vendor/translator-qjs.wasm to run web translator '{}')",
            translator.label
        )
    }

    fn invoke_qjs_translator_abi(&self, module: &Module, payload: &str) -> Result<(String, u64)> {
        let mut store = self.new_store()?;
        let initial_fuel = store.get_fuel().unwrap_or(self.policy.fuel_limit);
        let linker = Linker::new(&self.engine);
        let instance = linker
            .instantiate(&mut store, module)
            .map_err(|e| anyhow::anyhow!("failed to instantiate translator-qjs.wasm: {e:#}"))?;

        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| anyhow::anyhow!("translator-qjs.wasm missing exported 'memory'"))?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "alloc")
            .or_else(|_| instance.get_typed_func::<i32, i32>(&mut store, "qjs_alloc"))
            .map_err(|e| anyhow::anyhow!("translator-qjs.wasm missing 'alloc(i32)->i32': {e:#}"))?;
        let run = instance
            .get_typed_func::<(i32, i32), i64>(&mut store, "eval_translator")
            .or_else(|_| instance.get_typed_func::<(i32, i32), i64>(&mut store, "translate_json"))
            .map_err(|e| {
                anyhow::anyhow!(
                    "translator-qjs.wasm missing 'eval_translator(i32,i32)->i64': {e:#}"
                )
            })?;

        let bytes = payload.as_bytes();
        let len = i32::try_from(bytes.len()).context("translator payload exceeds i32::MAX")?;
        let ptr = alloc
            .call(&mut store, len)
            .map_err(|e| anyhow::anyhow!("translator alloc trapped: {e:#}"))?;
        if ptr < 0 {
            bail!("translator alloc returned negative pointer {ptr}");
        }
        memory
            .write(&mut store, ptr as usize, bytes)
            .map_err(|e| anyhow::anyhow!("failed writing payload into guest memory: {e:#}"))?;

        let packed = run
            .call(&mut store, (ptr, len))
            .map_err(|e| anyhow::anyhow!("translator execution trapped: {e:#}"))?
            as u64;
        let out_ptr = (packed >> 32) as usize;
        let out_len = (packed & 0xffff_ffff) as usize;
        let mut out_buf = vec![0u8; out_len];
        memory
            .read(&store, out_ptr, &mut out_buf)
            .map_err(|e| anyhow::anyhow!("failed reading translator output from memory: {e:#}"))?;

        let remaining_fuel = store.get_fuel().unwrap_or(0);
        let text = String::from_utf8(out_buf)
            .context("translator-qjs.wasm output was not valid UTF-8")?;
        Ok((text, initial_fuel.saturating_sub(remaining_fuel)))
    }
}

pub(crate) fn default_cwasm_cache_dir() -> PathBuf {
    if let Ok(app_data) = std::env::var("APPDATA") {
        if !app_data.trim().is_empty() {
            return PathBuf::from(app_data)
                .join("zotero-next")
                .join("wasm-cache");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("zotero-next").join("wasm-cache");
        }
    }
    std::env::temp_dir().join("zotero-next-wasm-cache")
}

fn validate_cache_file(cache_path: &Path) -> Result<()> {
    let meta = fs::metadata(cache_path)
        .with_context(|| format!(".cwasm cache file missing: {}", cache_path.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        bail!("invalid .cwasm cache file: {}", cache_path.display());
    }
    Ok(())
}

fn is_cache_fresh(wasm_path: &Path, cache_path: &Path) -> bool {
    let Ok(wasm_meta) = fs::metadata(wasm_path) else {
        return false;
    };
    let Ok(cache_meta) = fs::metadata(cache_path) else {
        return false;
    };
    if !cache_meta.is_file() || cache_meta.len() == 0 {
        return false;
    }
    match (wasm_meta.modified(), cache_meta.modified()) {
        (Ok(w_mod), Ok(c_mod)) => c_mod >= w_mod,
        _ => true,
    }
}
