//! Wasmtime 50.0.2 sandbox engine with fuel metering, epoch interruption,
//! memory limits (`StoreLimitsBuilder`), `.cwasm` AOT precompilation disk cache,
//! host policy enforcement, synchronous `zinc:plugin@0.1.0` Component Model
//! dynamic execution, out-of-process `ZhwBridge` NDJSON client, and
//! Wizer-preinitialized QuickJS translator execution.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use wasmtime::component::types::{ComponentFunc, ComponentItem};
use wasmtime::component::{
    Component, ComponentExportIndex, Func, Linker as ComponentLinker, LinkerInstance,
    ResourceDynamic, ResourceType, Type, Val,
};
use wasmtime::{
    AsContextMut, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder,
    UpdateDeadline,
};
use zn_plugin_sup::{
    Grants, NdjsonFramer, WireError, WireResult, encode_rpc_message, max_frame_bytes,
};

use crate::io_bridge::import_text_auto;
use crate::translators::TranslatorMeta;

mod deadline;
pub(crate) use deadline::{remaining_call_budget, while_waiting_for_user};

/// Default hard linear-memory limit per sandboxed Wasm store (64 MiB).
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// Default fuel budget per untrusted translator / plugin invocation.
pub const DEFAULT_FUEL_LIMIT: u64 = 10_000_000;
/// Default per-call import invocation cap matching `plugin-host-wasmtime` (`zhw`).
pub const DEFAULT_MAX_IMPORT_CALLS: u64 = 1_000_000;
/// Largest `list<u8>` allowed across the Component Model host boundary in one call (16 MiB).
pub const MAX_COMPONENT_BYTES_LIST: usize = 16 << 20;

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

/// Error returned by a host import handler invoked from a `zinc:plugin@0.1.0` component.
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentImportError {
    /// Typed WIT `types.error` variant (e.g. `{"tag":"permission-denied","val":"library.read"}`),
    /// returned as `result::err(...)` to the guest without trapping.
    Wit(Value),
    /// Unrecoverable host error that traps the component call.
    Trap(String),
}

impl ComponentImportError {
    pub fn wit(tag: &str, message: impl Into<String>) -> Self {
        Self::Wit(json!({ "tag": tag, "val": message.into() }))
    }

    pub fn permission_denied(permission_id: &str) -> Self {
        Self::wit("permission-denied", permission_id)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::wit("unavailable", message)
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::wit("invalid-argument", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::wit("not-found", message)
    }

    pub fn limit_exceeded(message: impl Into<String>) -> Self {
        Self::wit("limit-exceeded", message)
    }
}

/// Synchronous import dispatcher implemented by the host to answer `zinc:plugin/*@0.1.0` calls.
pub trait ComponentImportDispatcher: Send + Sync {
    fn call_import(
        &self,
        plugin_id: &str,
        iface: &str,
        func: &str,
        args: &[Value],
    ) -> std::result::Result<Value, ComponentImportError>;

    fn drop_resource(&self, _plugin_id: &str, _iface: &str, _resource: &str, _rep: u32) {}
}

pub(crate) struct ComponentStoreState {
    plugin_id: String,
    limits: StoreLimits,
    res_ids: Arc<HashMap<String, u32>>,
    next_rep: u32,
    import_calls: u64,
    max_import_calls: u64,
    dispatcher: Arc<dyn ComponentImportDispatcher>,
    /// Set by the watchdog of this store's own call. The engine epoch is shared by all plugin
    /// stores, so a tick alone does not say whose deadline passed.
    deadline_passed: Arc<AtomicBool>,
    /// Imports that failed and have no way to say so, already logged for this plugin.
    unanswered: HashSet<String>,
}

/// Epoch ticks an instantiation from [`WasmSandboxEngine::instantiate_raw`] may take. Calls of
/// other documents advance that engine's clock meanwhile, so one tick is not enough.
const RAW_INSTANTIATE_TICKS: u64 = 1200;

impl ComponentStoreState {
    /// Starts a new call's count of host import calls (the per-call cap of
    /// [`DEFAULT_MAX_IMPORT_CALLS`]).
    pub(crate) fn reset_import_calls(&mut self) {
        self.import_calls = 0;
    }
}

/// Live instantiated `zinc:plugin@0.1.0` WebAssembly Component hosted in-process via Wasmtime 50.
pub struct ComponentInstanceHandle {
    plugin_id: String,
    policy: SandboxPolicy,
    store: Store<ComponentStoreState>,
    funcs: HashMap<(String, String), (Func, ComponentFunc)>,
}

impl std::fmt::Debug for ComponentInstanceHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComponentInstanceHandle")
            .field("plugin_id", &self.plugin_id)
            .field("exported_func_count", &self.funcs.len())
            .finish()
    }
}

impl ComponentInstanceHandle {
    /// Lists every exported `(short_iface, kebab_func)` discovered on this component.
    pub fn exported_functions(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self.funcs.keys().cloned().collect();
        out.sort();
        out
    }

    /// Returns `true` if this component exports `(iface, func)` (accepting kebab or camelCase
    /// names and optional `zinc:plugin/` / `@version` affixes).
    pub fn has_export(&self, iface: &str, func: &str) -> bool {
        let sh = short_iface_name(iface);
        let fk = kebab_case(func);
        self.funcs.contains_key(&(sh.clone(), fk))
            || self.funcs.contains_key(&(sh, func.to_owned()))
    }

    /// Invokes an exported component function dynamically using the `zhw` JSON wire shape,
    /// returning a [`WireResult`] (`Ok(Value)` or `Err(WireError)`).
    pub fn call_export(&mut self, iface: &str, func_name: &str, args: &[Value]) -> WireResult {
        let sh = short_iface_name(iface);
        let fk = kebab_case(func_name);
        let Some((func, fty)) = self
            .funcs
            .get(&(sh.clone(), fk))
            .or_else(|| self.funcs.get(&(sh.clone(), func_name.to_owned())))
            .cloned()
        else {
            return WireResult::Err(WireError::NoSuchExport {
                iface: sh,
                func: camel_case(func_name),
            });
        };

        let ids = self.store.data().res_ids.clone();
        let res_ctx = ResIds {
            iface: "",
            ids: &ids,
        };
        let mut params = Vec::new();
        for (i, (pname, pty)) in fty.params().enumerate() {
            let a = args.get(i).unwrap_or(&Value::Null);
            match json_to_component_val(&mut self.store, &pty, a, &res_ctx) {
                Ok(v) => params.push(v),
                Err(e) => {
                    return WireResult::Err(WireError::Internal {
                        message: format!("argument {pname}: {e:#}"),
                    });
                }
            }
        }

        let rtys: Vec<Type> = fty.results().collect();
        let mut results = vec![Val::Bool(false); rtys.len()];

        self.store.data_mut().import_calls = 0;
        if let Err(e) = self.store.set_fuel(self.policy.fuel_limit) {
            return WireResult::Err(WireError::Internal {
                message: format!("failed to reset component fuel: {e:#}"),
            });
        }
        self.store.set_epoch_deadline(1);

        if let Err(e) = func.call(&mut self.store, &params, &mut results) {
            return WireResult::Err(WireError::Trap {
                message: format!("{e:#}"),
                stack: None,
            });
        }

        match (results.first(), rtys.first()) {
            (None, _) => WireResult::Ok(Value::Null),
            (Some(Val::Result(Ok(p))), rty) => match p {
                Some(p) => {
                    let ok_ty = match rty {
                        Some(Type::Result(rt)) => rt.ok(),
                        _ => None,
                    };
                    match component_val_to_json(&mut self.store, p, ok_ty.as_ref()) {
                        Ok(v) => WireResult::Ok(v),
                        Err(e) => WireResult::Err(WireError::Internal {
                            message: format!("{e:#}"),
                        }),
                    }
                }
                None => WireResult::Ok(Value::Null),
            },
            (Some(Val::Result(Err(p))), rty) => {
                let err_ty = match rty {
                    Some(Type::Result(rt)) => rt.err(),
                    _ => None,
                };
                let payload = match p {
                    Some(p) => component_val_to_json(&mut self.store, p, err_ty.as_ref())
                        .unwrap_or(Value::Null),
                    None => Value::Null,
                };
                WireResult::Err(WireError::Wit { payload })
            }
            (Some(v), rty) => match component_val_to_json(&mut self.store, v, rty) {
                Ok(v) => WireResult::Ok(v),
                Err(e) => WireResult::Err(WireError::Internal {
                    message: format!("{e:#}"),
                }),
            },
        }
    }
}

/// Wasmtime 50.0.2 sandbox engine configured for safe untrusted Wasm execution and AOT caching.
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
    /// Creates a new Wasmtime 50.0.2 engine with:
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
        // The ELF symbol table of a `.cwasm` only serves profilers and `wasmtime objdump`; dropping
        // it shrinks every newly written AOT cache file and the mmap that loads it.
        config.debug_symbols(false);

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

    /// Instantiates a `zinc:plugin@0.1.0` WebAssembly Component dynamically, linking every
    /// imported interface and resource against `dispatcher` and indexing all exported functions.
    pub fn instantiate_component(
        &self,
        plugin_id: &str,
        comp: &Component,
        policy: SandboxPolicy,
        dispatcher: Arc<dyn ComponentImportDispatcher>,
    ) -> Result<ComponentInstanceHandle> {
        let (linker, res_ids) = build_component_linker(&self.engine, comp)
            .map_err(|e| anyhow::anyhow!("failed to link component for '{plugin_id}': {e:#}"))?;
        let pre = linker
            .instantiate_pre(comp)
            .map_err(|e| anyhow::anyhow!("failed to pre-instantiate '{plugin_id}': {e:#}"))?;

        let limits = StoreLimitsBuilder::new()
            .memory_size(policy.memory_limit_bytes)
            .table_elements(policy.table_elements_limit)
            .instances(policy.max_instances)
            .tables(policy.max_tables)
            .memories(policy.max_memories)
            .build();
        let fuel = policy.fuel_limit;
        let state = ComponentStoreState {
            plugin_id: plugin_id.to_owned(),
            limits,
            res_ids,
            next_rep: 1,
            import_calls: 0,
            max_import_calls: DEFAULT_MAX_IMPORT_CALLS,
            dispatcher,
            deadline_passed: Arc::default(),
            unanswered: HashSet::new(),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(fuel)
            .map_err(|e| anyhow::anyhow!("failed to set component store fuel: {e:#}"))?;
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|ctx| {
            Ok(if ctx.data().deadline_passed.load(Ordering::SeqCst) {
                UpdateDeadline::Interrupt
            } else {
                UpdateDeadline::Continue(1)
            })
        });

        let inst = pre
            .instantiate(&mut store)
            .map_err(|e| anyhow::anyhow!("failed to instantiate component '{plugin_id}': {e:#}"))?;

        let mut funcs = HashMap::new();
        for (name, ext) in comp.component_type().exports(&self.engine) {
            if let ComponentItem::ComponentInstance(ci) = ext.ty {
                let Some(iidx) = inst.get_export_index(&mut store, None, name) else {
                    continue;
                };
                for (fname, e) in ci.exports(&self.engine) {
                    if let ComponentItem::ComponentFunc(ft) = e.ty {
                        let fidx: Option<ComponentExportIndex> =
                            inst.get_export_index(&mut store, Some(&iidx), fname);
                        if let Some(func) = fidx.and_then(|i| inst.get_func(&mut store, i)) {
                            funcs.insert((short_iface_name(name), fname.to_owned()), (func, ft));
                        }
                    }
                }
            }
        }

        Ok(ComponentInstanceHandle {
            plugin_id: plugin_id.to_owned(),
            policy,
            store,
            funcs,
        })
    }

    /// An engine for document-format instances (`zinc:plugin/document-format`): the same component
    /// model and Cranelift settings as [`Self::new`], but with fuel metering off. A document
    /// instance decodes whole page images, which costs billions of guest instructions, so fuel
    /// would only slow it down; its calls are bounded by epoch deadlines instead (see
    /// `document_format`). It has its own engine so that those deadlines never interrupt the
    /// plugin calls of the main engine, and the other way round.
    pub fn for_document_formats() -> Result<Self> {
        let mut config = Config::new();
        config.consume_fuel(false);
        config.epoch_interruption(true);
        config.wasm_component_model(true);
        config.parallel_compilation(true);
        config.debug_symbols(false);
        let engine = Engine::new(&config)
            .map_err(|e| anyhow::anyhow!("failed to initialize Wasmtime engine: {e:#}"))?;
        Ok(Self {
            engine,
            policy: SandboxPolicy::default(),
        })
    }

    /// Links every import of `comp` like [`Self::instantiate_component`] does (host imports through
    /// a dispatcher, minimal WASI stubs) and pre-instantiates it, so that many instances can be
    /// made cheaply with [`Self::instantiate_raw`].
    pub(crate) fn pre_instantiate(
        &self,
        plugin_id: &str,
        comp: &Component,
    ) -> Result<(wasmtime::component::InstancePre<ComponentStoreState>, Arc<HashMap<String, u32>>)> {
        let (linker, res_ids) = build_component_linker(&self.engine, comp)
            .map_err(|e| anyhow::anyhow!("failed to link component for '{plugin_id}': {e:#}"))?;
        let pre = linker
            .instantiate_pre(comp)
            .map_err(|e| anyhow::anyhow!("failed to pre-instantiate '{plugin_id}': {e:#}"))?;
        Ok((pre, res_ids))
    }

    /// Makes one instance from a [`Self::pre_instantiate`] result, in a store limited to
    /// `memory_limit_bytes` of linear memory. Fuel is not set (use it with an engine from
    /// [`Self::for_document_formats`]); the caller sets the epoch deadline before each call, and
    /// reaching it traps.
    pub(crate) fn instantiate_raw(
        &self,
        plugin_id: &str,
        pre: &wasmtime::component::InstancePre<ComponentStoreState>,
        res_ids: Arc<HashMap<String, u32>>,
        memory_limit_bytes: usize,
        dispatcher: Arc<dyn ComponentImportDispatcher>,
    ) -> Result<(Store<ComponentStoreState>, wasmtime::component::Instance)> {
        let policy = SandboxPolicy::default();
        let limits = StoreLimitsBuilder::new()
            .memory_size(memory_limit_bytes)
            .table_elements(policy.table_elements_limit)
            .instances(policy.max_instances)
            .tables(policy.max_tables)
            .memories(policy.max_memories)
            .build();
        let state = ComponentStoreState {
            plugin_id: plugin_id.to_owned(),
            limits,
            res_ids,
            next_rep: 1,
            import_calls: 0,
            max_import_calls: DEFAULT_MAX_IMPORT_CALLS,
            dispatcher,
            deadline_passed: Arc::default(),
            unanswered: HashSet::new(),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_epoch_deadline(RAW_INSTANTIATE_TICKS);
        let instance = pre
            .instantiate(&mut store)
            .map_err(|e| anyhow::anyhow!("failed to instantiate component '{plugin_id}': {e:#}"))?;
        Ok((store, instance))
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

// ============================================================================
// Dynamic Component Model Linker + `Val <-> JSON` (`plugin-host-wasmtime` parity)
// ============================================================================

fn build_component_linker(
    engine: &Engine,
    comp: &Component,
) -> wasmtime::Result<(ComponentLinker<ComponentStoreState>, Arc<HashMap<String, u32>>)> {
    let ct = comp.component_type();
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut seen: Vec<(ResourceType, u32)> = Vec::new();
    for (name, ext) in ct.imports(engine) {
        if let ComponentItem::ComponentInstance(ci) = ext.ty {
            let iface = strip_iface_version(name);
            for (n, e) in ci.exports(engine) {
                if let ComponentItem::Resource(rt) = e.ty {
                    let id = match seen.iter().find(|(t, _)| *t == rt) {
                        Some((_, id)) => *id,
                        None => {
                            let id = seen.len() as u32 + 1;
                            seen.push((rt, id));
                            id
                        }
                    };
                    ids.insert(format!("{iface}#{n}"), id);
                }
            }
        }
    }
    let ids = Arc::new(ids);
    let mut linker: ComponentLinker<ComponentStoreState> = ComponentLinker::new(engine);

    for (name, ext) in ct.imports(engine) {
        match ext.ty {
            ComponentItem::ComponentInstance(ci) => {
                let iface = strip_iface_version(name);
                let mut li = linker.instance(name)?;
                for (n, e) in ci.exports(engine) {
                    match e.ty {
                        ComponentItem::ComponentFunc(_) => {
                            define_component_import_func(&mut li, &iface, n, ids.clone())?;
                        }
                        ComponentItem::Resource(_) => {
                            let tid = ids[&format!("{iface}#{n}")];
                            let is_wasi = iface.starts_with("wasi:");
                            let di = iface.clone();
                            let dn = n.to_owned();
                            li.resource(n, ResourceType::host_dynamic(tid), move |cx, rep| {
                                if !is_wasi {
                                    let d = cx.data();
                                    d.dispatcher.drop_resource(&d.plugin_id, &di, &dn, rep);
                                }
                                Ok(())
                            })?;
                        }
                        _ => {}
                    }
                }
            }
            ComponentItem::ComponentFunc(_) => {
                wasmtime::bail!("root-level component function import '{name}' is not supported");
            }
            _ => {}
        }
    }

    Ok((linker, ids))
}

fn define_component_import_func(
    li: &mut LinkerInstance<'_, ComponentStoreState>,
    iface: &str,
    fname: &str,
    ids: Arc<HashMap<String, u32>>,
) -> wasmtime::Result<()> {
    let iface = iface.to_owned();
    let f = fname.to_owned();
    let is_wasi = iface.starts_with("wasi:");
    li.func_new(fname, move |mut cx, ty, params, results| {
        if !is_wasi || !iface.starts_with("wasi:clocks/") {
            let d = cx.data_mut();
            d.import_calls = d.import_calls.saturating_add(1);
            if d.import_calls > d.max_import_calls {
                let max = d.max_import_calls;
                wasmtime::bail!("plugin exceeded import call limit ({max})");
            }
        }
        if is_wasi {
            return handle_wasi_stub(&mut cx, &iface, &f, params, results);
        }

        let param_tys: Vec<Type> = ty.params().map(|(_, t)| t).collect();
        let mut args: Vec<Value> = params
            .iter()
            .enumerate()
            .map(|(i, p)| component_val_to_json(&mut cx, p, param_tys.get(i)))
            .collect::<std::result::Result<_, _>>()
            .map_err(|e| wasmtime::format_err!("{e:#}"))?;

        let ctor = f.strip_prefix("[constructor]").map(str::to_owned);
        let mut ctor_rep = 0u32;
        if ctor.is_some() {
            ctor_rep = cx.data().next_rep;
            cx.data_mut().next_rep = cx.data().next_rep.saturating_add(1);
            args.insert(0, json!(ctor_rep));
        }

        let plugin_id = cx.data().plugin_id.clone();
        let dispatcher = cx.data().dispatcher.clone();
        let outcome = dispatcher.call_import(&plugin_id, &iface, &f, &args);

        if let Some(name) = ctor {
            let tid = *ids
                .get(&format!("{iface}#{name}"))
                .ok_or_else(|| wasmtime::format_err!("unknown resource {name}"))?;
            results[0] = Val::Resource(
                ResourceDynamic::new_own(ctor_rep, tid).try_into_resource_any(&mut cx)?,
            );
            return Ok(());
        }

        let rtys: Vec<Type> = ty.results().collect();
        let res_ctx = ResIds {
            iface: &iface,
            ids: &ids,
        };
        match outcome {
            Ok(value) => match rtys.first() {
                None => {}
                Some(Type::Result(rt)) => {
                    let payload = match rt.ok() {
                        Some(t) => Some(Box::new(
                            json_to_component_val(&mut cx, &t, &value, &res_ctx)
                                .map_err(|e| wasmtime::format_err!("{e:#}"))?,
                        )),
                        None => None,
                    };
                    results[0] = Val::Result(Ok(payload));
                }
                Some(t) => {
                    results[0] = json_to_component_val(&mut cx, t, &value, &res_ctx)
                        .map_err(|e| wasmtime::format_err!("{e:#}"))?;
                }
            },
            Err(ComponentImportError::Wit(payload)) => {
                if let Some(Type::Result(rt)) = rtys.first() {
                    let p = match rt.err() {
                        Some(t) => Some(Box::new(
                            json_to_component_val(&mut cx, &t, &payload, &res_ctx)
                                .map_err(|e| wasmtime::format_err!("{e:#}"))?,
                        )),
                        None => None,
                    };
                    results[0] = Val::Result(Err(p));
                } else {
                    // The WIT gives this function no way to fail, and a trap would stop the
                    // plugin: it gets an empty value.
                    if let (Some(slot), Some(ty)) = (results.first_mut(), rtys.first()) {
                        *slot = empty_val(ty).ok_or_else(|| {
                            wasmtime::format_err!("host import {iface}#{f} failed: {payload}")
                        })?;
                    }
                    if cx.data_mut().unanswered.insert(format!("{iface}#{f}")) {
                        log::warn!(
                            target: "zinc_plugin",
                            "[{plugin_id}] {iface}#{f} failed and was answered with an empty value: {payload}"
                        );
                    }
                }
            }
            Err(ComponentImportError::Trap(msg)) => {
                wasmtime::bail!("host import {iface}#{f} trapped: {msg}");
            }
        }
        Ok(())
    })
}

/// The empty value of a type: false, zero, "", an empty list, `none`, the first case. `None` for a
/// resource handle, which cannot be made up.
fn empty_val(ty: &Type) -> Option<Val> {
    Some(match ty {
        Type::Bool => Val::Bool(false),
        Type::S8 => Val::S8(0),
        Type::U8 => Val::U8(0),
        Type::S16 => Val::S16(0),
        Type::U16 => Val::U16(0),
        Type::S32 => Val::S32(0),
        Type::U32 => Val::U32(0),
        Type::S64 => Val::S64(0),
        Type::U64 => Val::U64(0),
        Type::Float32 => Val::Float32(0.0),
        Type::Float64 => Val::Float64(0.0),
        Type::Char => Val::Char('\0'),
        Type::String => Val::String(String::new()),
        Type::List(_) => Val::List(Vec::new()),
        Type::Option(_) => Val::Option(None),
        Type::Flags(_) => Val::Flags(Vec::new()),
        Type::Enum(e) => Val::Enum(e.names().next()?.to_owned()),
        Type::Record(r) => Val::Record(
            r.fields()
                .map(|f| Some((f.name.to_owned(), empty_val(&f.ty)?)))
                .collect::<Option<_>>()?,
        ),
        Type::Tuple(t) => Val::Tuple(t.types().map(|t| empty_val(&t)).collect::<Option<_>>()?),
        Type::Variant(v) => {
            let case = v.cases().next()?;
            let payload = match case.ty {
                Some(t) => Some(Box::new(empty_val(&t)?)),
                None => None,
            };
            Val::Variant(case.name.to_owned(), payload)
        }
        Type::Result(r) => Val::Result(Ok(match r.ok() {
            Some(t) => Some(Box::new(empty_val(&t)?)),
            None => None,
        })),
        _ => return None,
    })
}

/// A fresh pseudo-random number for the WASI random stubs: clock time mixed with a counter
/// (splitmix64). Not for cryptography; the stubs never were.
fn wasi_stub_random_u64() -> u64 {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut z = nanos ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Minimal sandboxed WASI Preview 2 stubs (no filesystem, no network, no env leakage)
/// so Rust/QuickJS guests compiled for `wasm32-wasip2` instantiate cleanly in-process.
fn handle_wasi_stub(
    cx: &mut wasmtime::StoreContextMut<'_, ComponentStoreState>,
    iface: &str,
    func: &str,
    params: &[Val],
    results: &mut [Val],
) -> wasmtime::Result<()> {
    if iface.starts_with("wasi:clocks/wall-clock") && func == "now" {
        let dur = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        if !results.is_empty() {
            results[0] = Val::Record(vec![
                ("seconds".to_owned(), Val::U64(dur.as_secs())),
                ("nanoseconds".to_owned(), Val::U32(dur.subsec_nanos())),
            ]);
        }
        return Ok(());
    }
    if iface.starts_with("wasi:clocks/monotonic-clock") && func == "now" {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        if !results.is_empty() {
            results[0] = Val::U64(nanos);
        }
        return Ok(());
    }
    // Rust's standard library seeds every `HashMap` from `insecure-seed`, so a guest that uses
    // one traps on the first insert without this (the generic fallback answers `none`, but the
    // function returns a pair of numbers).
    if iface.starts_with("wasi:random/insecure-seed") && func == "insecure-seed" {
        if !results.is_empty() {
            let a = wasi_stub_random_u64();
            let b = wasi_stub_random_u64().rotate_left(29) ^ 0xD6E8_FEB8_6659_FD93;
            results[0] = Val::Tuple(vec![Val::U64(a), Val::U64(b)]);
        }
        return Ok(());
    }
    if (iface.starts_with("wasi:random/random") && func == "get-random-u64")
        || (iface.starts_with("wasi:random/insecure") && func == "get-insecure-random-u64")
    {
        if !results.is_empty() {
            results[0] = Val::U64(wasi_stub_random_u64());
        }
        return Ok(());
    }
    if (iface.starts_with("wasi:random/random") && func == "get-random-bytes")
        || (iface.starts_with("wasi:random/insecure") && func == "get-insecure-random-bytes")
    {
        let len = match params.first() {
            Some(Val::U64(n)) => (*n).min(64 * 1024) as usize,
            _ => 0,
        };
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64
            ^ 0x9E37_79B9_7F4A_7C15;
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            bytes.push(Val::U8((seed >> 33) as u8));
        }
        if !results.is_empty() {
            results[0] = Val::List(bytes);
        }
        return Ok(());
    }
    if iface.starts_with("wasi:cli/environment") {
        if !results.is_empty() {
            results[0] = Val::List(Vec::new());
        }
        return Ok(());
    }
    if iface.starts_with("wasi:cli/stdout") || iface.starts_with("wasi:cli/stderr") {
        let ids = cx.data().res_ids.clone();
        if let Some(&tid) = ids
            .iter()
            .find(|(k, _)| k.ends_with("#output-stream"))
            .map(|(_, v)| v)
        {
            if !results.is_empty() {
                results[0] = Val::Resource(
                    ResourceDynamic::new_own(1, tid).try_into_resource_any(&mut *cx)?,
                );
            }
            return Ok(());
        }
    }
    if iface.starts_with("wasi:io/streams") {
        if func.ends_with("blocking-write-and-flush") || func.ends_with("write") || func.ends_with("flush") {
            if !results.is_empty() {
                results[0] = Val::Result(Ok(None));
            }
            return Ok(());
        }
        if func.ends_with("check-write") {
            if !results.is_empty() {
                results[0] = Val::Result(Ok(Some(Box::new(Val::U64(65536)))));
            }
            return Ok(());
        }
    }
    if !results.is_empty() {
        results[0] = Val::Option(None);
    }
    Ok(())
}

/// Converts a kebab-case WIT name to camelCase (e.g. `"item-key"` -> `"itemKey"`).
pub fn camel_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut up = false;
    for c in s.chars() {
        if c == '-' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Converts a camelCase name to kebab-case (e.g. `"onMenuCommand"` -> `"on-menu-command"`).
pub fn kebab_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            if prev_lower {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
            prev_lower = false;
        } else {
            out.push(c);
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        }
    }
    out
}

/// Strips trailing `@version` from a WIT interface name (`"zinc:plugin/prefs@0.1.0"` -> `"zinc:plugin/prefs"`).
pub fn strip_iface_version(name: &str) -> String {
    match name.rfind('@') {
        Some(i) => name[..i].to_owned(),
        None => name.to_owned(),
    }
}

/// Returns the short interface name without package or version (`"zinc:plugin/ui-events@0.1.0"` -> `"ui-events"`).
pub fn short_iface_name(name: &str) -> String {
    strip_iface_version(name)
        .trim_start_matches("zinc:plugin/")
        .to_owned()
}

/// Context needed to rebuild resource handles during JSON -> `Val` conversion.
pub struct ResIds<'a> {
    pub iface: &'a str,
    pub ids: &'a HashMap<String, u32>,
}

/// Converts a Wasmtime Component Model [`Val`] to the `zhw` / `jco` JSON wire representation.
pub fn component_val_to_json(
    cx: &mut impl AsContextMut,
    v: &Val,
    ty: Option<&Type>,
) -> Result<Value> {
    Ok(match v {
        Val::Bool(b) => json!(b),
        Val::S8(n) => json!(n),
        Val::U8(n) => json!(n),
        Val::S16(n) => json!(n),
        Val::U16(n) => json!(n),
        Val::S32(n) => json!(n),
        Val::U32(n) => json!(n),
        Val::S64(n) => json!({ "$big": n.to_string() }),
        Val::U64(n) => json!({ "$big": n.to_string() }),
        Val::Float32(f) => serde_json::Number::from_f64(*f as f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        Val::Float64(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        Val::Char(c) => Value::String(c.to_string()),
        Val::String(s) => Value::String(s.clone()),
        Val::List(items) => {
            if let Some(Type::List(lt)) = ty {
                let et = lt.ty();
                if et == Type::U8 {
                    check_bytes_len(items.len())?;
                    let bytes: Vec<u8> = items
                        .iter()
                        .map(|i| if let Val::U8(b) = i { *b } else { 0 })
                        .collect();
                    json!({ "$bytes": base64_encode(&bytes) })
                } else {
                    Value::Array(
                        items
                            .iter()
                            .map(|i| component_val_to_json(cx, i, Some(&et)))
                            .collect::<Result<_>>()?,
                    )
                }
            } else if !items.is_empty() && items.iter().all(|i| matches!(i, Val::U8(_))) {
                check_bytes_len(items.len())?;
                let bytes: Vec<u8> = items
                    .iter()
                    .map(|i| if let Val::U8(b) = i { *b } else { 0 })
                    .collect();
                json!({ "$bytes": base64_encode(&bytes) })
            } else {
                Value::Array(
                    items
                        .iter()
                        .map(|i| component_val_to_json(cx, i, None))
                        .collect::<Result<_>>()?,
                )
            }
        }
        Val::FixedLengthList(items) => Value::Array(
            items
                .iter()
                .map(|i| component_val_to_json(cx, i, None))
                .collect::<Result<_>>()?,
        ),
        Val::Tuple(items) => {
            if let Some(Type::Tuple(tt)) = ty {
                let tys: Vec<Type> = tt.types().collect();
                Value::Array(
                    items
                        .iter()
                        .enumerate()
                        .map(|(idx, i)| component_val_to_json(cx, i, tys.get(idx)))
                        .collect::<Result<_>>()?,
                )
            } else {
                Value::Array(
                    items
                        .iter()
                        .map(|i| component_val_to_json(cx, i, None))
                        .collect::<Result<_>>()?,
                )
            }
        }
        Val::Map(kv) => Value::Array(
            kv.iter()
                .map(|(k, v)| {
                    Ok(json!([
                        component_val_to_json(cx, k, None)?,
                        component_val_to_json(cx, v, None)?
                    ]))
                })
                .collect::<Result<_>>()?,
        ),
        Val::Record(fields) => {
            let mut m = Map::new();
            for (name, val) in fields {
                let fty = match ty {
                    Some(Type::Record(rt)) => rt.fields().find(|f| f.name == name).map(|f| f.ty),
                    _ => None,
                };
                let j = component_val_to_json(cx, val, fty.as_ref())?;
                if !j.is_null() {
                    m.insert(camel_case(name), j);
                }
            }
            Value::Object(m)
        }
        Val::Variant(name, payload) => {
            let mut m = Map::new();
            m.insert("tag".to_owned(), Value::String(name.clone()));
            if let Some(p) = payload {
                let pty = match ty {
                    Some(Type::Variant(vt)) => {
                        vt.cases().find(|c| c.name == name).and_then(|c| c.ty)
                    }
                    _ => None,
                };
                m.insert(
                    "val".to_owned(),
                    component_val_to_json(cx, p, pty.as_ref())?,
                );
            }
            Value::Object(m)
        }
        Val::Enum(s) => Value::String(s.clone()),
        Val::Option(None) => Value::Null,
        Val::Option(Some(x)) => {
            let inner = match ty {
                Some(Type::Option(ot)) => Some(ot.ty()),
                _ => None,
            };
            let j = component_val_to_json(cx, x, inner.as_ref())?;
            if matches!(**x, Val::Option(_)) {
                json!({ "tag": "some", "val": j })
            } else {
                j
            }
        }
        Val::Result(r) => {
            let (tag, p, inner_ty) = match r {
                Ok(p) => (
                    "ok",
                    p,
                    match ty {
                        Some(Type::Result(rt)) => rt.ok(),
                        _ => None,
                    },
                ),
                Err(p) => (
                    "err",
                    p,
                    match ty {
                        Some(Type::Result(rt)) => rt.err(),
                        _ => None,
                    },
                ),
            };
            let mut m = Map::new();
            m.insert("tag".to_owned(), json!(tag));
            if let Some(p) = p {
                m.insert(
                    "val".to_owned(),
                    component_val_to_json(cx, p, inner_ty.as_ref())?,
                );
            }
            Value::Object(m)
        }
        Val::Flags(names) => {
            Value::Object(names.iter().map(|n| (camel_case(n), Value::Bool(true))).collect())
        }
        Val::Resource(ra) => {
            let r = ResourceDynamic::try_from_resource_any(*ra, cx.as_context_mut())
                .map_err(|e| anyhow::anyhow!("not a host resource: {e:#}"))?;
            json!(r.rep() as i32)
        }
        other => bail!("unsupported component Val kind: {other:?}"),
    })
}

/// Converts a `zhw` / `jco` JSON value into a typed Wasmtime Component Model [`Val`].
pub fn json_to_component_val(
    cx: &mut impl AsContextMut,
    ty: &Type,
    j: &Value,
    res: &ResIds<'_>,
) -> Result<Val> {
    Ok(match ty {
        Type::Bool => Val::Bool(j.as_bool().ok_or_else(|| anyhow::anyhow!("expected bool, got {j}"))?),
        Type::S8 => Val::S8(json_to_i64(j)? as i8),
        Type::U8 => Val::U8(json_to_u64(j)? as u8),
        Type::S16 => Val::S16(json_to_i64(j)? as i16),
        Type::U16 => Val::U16(json_to_u64(j)? as u16),
        Type::S32 => Val::S32(json_to_i64(j)? as i32),
        Type::U32 => Val::U32(json_to_u64(j)? as u32),
        Type::S64 => Val::S64(json_to_i64(j)?),
        Type::U64 => Val::U64(json_to_u64(j)?),
        Type::Float32 => Val::Float32(j.as_f64().unwrap_or(f64::NAN) as f32),
        Type::Float64 => Val::Float64(j.as_f64().unwrap_or(f64::NAN)),
        Type::Char => Val::Char(
            j.as_str()
                .and_then(|s| s.chars().next())
                .ok_or_else(|| anyhow::anyhow!("expected char, got {j}"))?,
        ),
        Type::String => Val::String(
            j.as_str()
                .ok_or_else(|| anyhow::anyhow!("expected string, got {j}"))?
                .to_owned(),
        ),
        Type::List(l) => {
            let et = l.ty();
            if let (Type::U8, Some(b)) = (&et, j.get("$bytes").and_then(Value::as_str)) {
                check_bytes_len(b.len() / 4 * 3)?;
                let bytes = base64_decode(b)?;
                Val::List(bytes.into_iter().map(Val::U8).collect())
            } else {
                let arr = j
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("expected list, got {j}"))?;
                Val::List(
                    arr.iter()
                        .map(|x| json_to_component_val(cx, &et, x, res))
                        .collect::<Result<_>>()?,
                )
            }
        }
        Type::Record(r) => {
            let obj = j
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("expected record, got {j}"))?;
            let mut out = Vec::new();
            for f in r.fields() {
                let v = obj
                    .get(&camel_case(f.name))
                    .or_else(|| obj.get(f.name))
                    .unwrap_or(&Value::Null);
                out.push((
                    f.name.to_owned(),
                    json_to_component_val(cx, &f.ty, v, res)
                        .with_context(|| format!("field {}", f.name))?,
                ));
            }
            Val::Record(out)
        }
        Type::Tuple(t) => {
            let arr = j
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("expected tuple, got {j}"))?;
            Val::Tuple(
                t.types()
                    .zip(arr)
                    .map(|(t, x)| json_to_component_val(cx, &t, x, res))
                    .collect::<Result<_>>()?,
            )
        }
        Type::Variant(v) => {
            let tag = j
                .get("tag")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("expected variant {{tag,val}}, got {j}"))?;
            let case = v
                .cases()
                .find(|c| c.name == tag || camel_case(c.name) == tag)
                .ok_or_else(|| anyhow::anyhow!("unknown variant case {tag}"))?;
            let payload = match case.ty {
                Some(t) => Some(Box::new(json_to_component_val(
                    cx,
                    &t,
                    j.get("val").unwrap_or(&Value::Null),
                    res,
                )?)),
                None => None,
            };
            Val::Variant(case.name.to_owned(), payload)
        }
        Type::Enum(e) => {
            let s = j
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("expected enum string, got {j}"))?;
            let name = e
                .names()
                .find(|n| *n == s || camel_case(n) == s)
                .ok_or_else(|| anyhow::anyhow!("unknown enum case {s}"))?;
            Val::Enum(name.to_owned())
        }
        Type::Option(o) => {
            let inner_ty = o.ty();
            let present = if matches!(inner_ty, Type::Option(_)) {
                nested_option_some(j)
            } else {
                (!j.is_null()).then_some(j)
            };
            match present {
                None => Val::Option(None),
                Some(v) => Val::Option(Some(Box::new(json_to_component_val(
                    cx, &inner_ty, v, res,
                )?))),
            }
        }
        Type::Result(r) => {
            let tag = j.get("tag").and_then(Value::as_str).unwrap_or("ok");
            let (side, t) = if tag == "err" {
                (false, r.err())
            } else {
                (true, r.ok())
            };
            let p = match t {
                Some(t) => Some(Box::new(json_to_component_val(
                    cx,
                    &t,
                    j.get("val").unwrap_or(&Value::Null),
                    res,
                )?)),
                None => None,
            };
            Val::Result(if side { Ok(p) } else { Err(p) })
        }
        Type::Flags(f) => {
            let obj = j
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("expected flags object, got {j}"))?;
            Val::Flags(
                f.names()
                    .filter(|n| {
                        obj.get(&camel_case(n))
                            .or_else(|| obj.get(*n))
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    })
                    .map(str::to_owned)
                    .collect(),
            )
        }
        Type::Own(_) | Type::Borrow(_) => {
            let name = j
                .get("$zinc-resource")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("expected resource marker, got {j}"))?;
            let id = j
                .get("id")
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow::anyhow!("resource marker without id"))?;
            let key = format!("{}#{name}", res.iface);
            let tid = res
                .ids
                .get(&key)
                .or_else(|| {
                    let suffix = format!("#{name}");
                    res.ids.iter().find(|(k, _)| k.ends_with(&suffix)).map(|(_, v)| v)
                })
                .copied()
                .ok_or_else(|| anyhow::anyhow!("unknown resource {name}"))?;
            Val::Resource(
                ResourceDynamic::new_own(id as i32 as u32, tid)
                    .try_into_resource_any(cx.as_context_mut())
                    .map_err(|e| anyhow::anyhow!("resource conversion failed: {e:#}"))?,
            )
        }
        other => bail!("unsupported component type: {other:?}"),
    })
}

fn check_bytes_len(n: usize) -> Result<()> {
    if n > MAX_COMPONENT_BYTES_LIST {
        bail!("byte list too large ({n} bytes, max {MAX_COMPONENT_BYTES_LIST})");
    }
    Ok(())
}

fn nested_option_some(j: &Value) -> Option<&Value> {
    if j.is_null() {
        return None;
    }
    match j.get("tag").and_then(Value::as_str) {
        Some("none") if j.as_object().is_some_and(|o| o.len() == 1) => None,
        Some("some")
            if j.as_object()
                .is_some_and(|o| o.keys().all(|k| k == "tag" || k == "val")) =>
        {
            Some(j.get("val").unwrap_or(&Value::Null))
        }
        _ => Some(j),
    }
}

fn json_to_i64(j: &Value) -> Result<i64> {
    match j {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .ok_or_else(|| anyhow::anyhow!("bad integer {n}")),
        Value::Object(o) => o
            .get("$big")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("expected integer, got {j}"))?
            .parse::<i64>()
            .map_err(Into::into),
        Value::String(s) => Ok(s.parse()?),
        Value::Bool(b) => Ok(i64::from(*b)),
        _ => bail!("expected integer, got {j}"),
    }
}

fn json_to_u64(j: &Value) -> Result<u64> {
    match j {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().map(|f| f as u64))
            .ok_or_else(|| anyhow::anyhow!("bad unsigned integer {n}")),
        Value::Object(o) => o
            .get("$big")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("expected unsigned integer, got {j}"))?
            .parse::<u64>()
            .map_err(Into::into),
        Value::String(s) => Ok(s.parse()?),
        _ => bail!("expected unsigned integer, got {j}"),
    }
}

/// Zero-dependency RFC 4648 standard base64 encoder.
pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Zero-dependency RFC 4648 standard base64 decoder.
pub(crate) fn base64_decode(input: &str) -> Result<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 != 0 {
        bail!("invalid base64 length {}", clean.len());
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
        let b = val(chunk[1]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

// ============================================================================
// Optional Out-of-Process `zhw` NDJSON Subprocess Bridge (`plugin-host-wasmtime`)
// ============================================================================

/// Version & cache-key metadata reported by `zhw version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZhwVersionInfo {
    pub version: String,
    pub wasmtime: String,
    pub os: String,
    pub arch: String,
    pub opt: String,
    pub cache_key: String,
}

/// Out-of-process NDJSON stdio bridge to the Bun AOT `zhw` Wasmtime plugin host binary
/// (`plugin-host-wasmtime/`), using `zn-plugin-sup::rpc` framing & `WireResult` types.
pub struct ZhwBridge {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    max_frame_bytes: usize,
    native_interfaces: Vec<String>,
}

impl std::fmt::Debug for ZhwBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZhwBridge")
            .field("pid", &self.child.id())
            .field("native_interfaces", &self.native_interfaces)
            .finish()
    }
}

impl ZhwBridge {
    /// Locates the `zhw` binary using the exact priority order of
    /// `plugin-host/src/transport-wasmtime.ts`: `ZHW` -> `ZN_ZHW` -> packaged next to exe ->
    /// dev build under `plugin-host-wasmtime/target/release/zhw[.exe]`.
    pub fn find_binary() -> Option<PathBuf> {
        let exe_name = if cfg!(windows) { "zhw.exe" } else { "zhw" };
        for var in ["ZHW", "ZN_ZHW"] {
            if let Ok(p) = std::env::var(var) {
                let path = PathBuf::from(p.trim());
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join(exe_name));
                candidates.push(dir.join("..").join("Resources").join(exe_name));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(
                cwd.join("plugin-host-wasmtime")
                    .join("target")
                    .join("release")
                    .join(exe_name),
            );
            candidates.push(cwd.join("gpui-ui").join("out").join(exe_name));
            if let Some(parent) = cwd.parent() {
                candidates.push(
                    parent
                        .join("plugin-host-wasmtime")
                        .join("target")
                        .join("release")
                        .join(exe_name),
                );
            }
        }
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        if let Some(repo_root) = manifest_dir
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
        {
            candidates.push(
                repo_root
                    .join("plugin-host-wasmtime")
                    .join("target")
                    .join("release")
                    .join(exe_name),
            );
            candidates.push(repo_root.join("gpui-ui").join("out").join(exe_name));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    /// Queries `zhw version` to inspect its Wasmtime version and `.cwasm` `cacheKey`.
    pub fn probe_version(zhw_path: &Path) -> Result<ZhwVersionInfo> {
        let out = Command::new(zhw_path)
            .arg("version")
            .output()
            .with_context(|| format!("failed to run {} version", zhw_path.display()))?;
        if !out.status.success() {
            bail!(
                "zhw version exited with {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        serde_json::from_slice(&out.stdout).context("invalid JSON from zhw version")
    }

    /// Spawns `zhw run`, performs the `init` -> `ready` handshake, and returns a live bridge.
    pub fn spawn(zhw_path: &Path, max_memory_mb: usize) -> Result<Self> {
        let mut child = Command::new(zhw_path)
            .arg("run")
            .arg("--max-memory-mb")
            .arg(max_memory_mb.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to spawn zhw at {}", zhw_path.display()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("zhw child missing stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("zhw child missing stdout"))?;

        let mut bridge = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            max_frame_bytes: max_frame_bytes(max_memory_mb),
            native_interfaces: Vec::new(),
        };

        bridge.send_frame(&json!({
            "t": "init",
            "heartbeatMs": 1000,
            "maxMemoryMb": max_memory_mb,
            "maxImportCalls": DEFAULT_MAX_IMPORT_CALLS,
            "native": ["log", "prefs", "timers", "l10n", "app", "util"],
            "debugEnabled": false,
        }))?;

        loop {
            let msg = bridge.read_frame()?;
            if msg.get("t").and_then(Value::as_str) == Some("ready") {
                bridge.native_interfaces = msg
                    .get("interfaces")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                break;
            }
        }
        Ok(bridge)
    }

    pub fn native_interfaces(&self) -> &[String] {
        &self.native_interfaces
    }

    /// Loads a plugin into `zhw` using the exact `PluginSpec` wire shape.
    pub fn load_plugin(
        &mut self,
        plugin_id: &str,
        plugin_dir: &Path,
        cwasm: Option<&Path>,
        manifest: &Value,
        grants: &Grants,
        prefs: Option<&Value>,
    ) -> Result<WireResult> {
        let id = self.alloc_id();
        let mut spec = json!({
            "id": plugin_id,
            "dir": plugin_dir.to_string_lossy(),
            "manifest": manifest,
            "grants": grants,
        });
        if let Some(c) = cwasm {
            spec["cwasm"] = Value::String(c.to_string_lossy().into_owned());
        }
        if let Some(p) = prefs {
            spec["prefs"] = p.clone();
        }
        self.send_frame(&json!({ "t": "load", "id": id, "plugin": spec }))?;
        self.wait_reply(id, None)
    }

    /// Calls a plugin export through `zhw`, handling interleaved host `import` frames via `dispatcher`.
    pub fn call_export(
        &mut self,
        plugin_id: &str,
        iface: &str,
        func: &str,
        args: &[Value],
        timeout_ms: Option<u64>,
        dispatcher: &dyn ComponentImportDispatcher,
    ) -> Result<WireResult> {
        let id = self.alloc_id();
        let mut frame = json!({
            "t": "call",
            "id": id,
            "plugin": plugin_id,
            "iface": iface,
            "fn": func,
            "args": args,
        });
        if let Some(ms) = timeout_ms {
            frame["timeoutMs"] = json!(ms);
        }
        self.send_frame(&frame)?;
        self.wait_reply(id, Some(dispatcher))
    }

    /// Pushes updated live [`Grants`] for a loaded plugin into `zhw`.
    pub fn update_grants(&mut self, plugin_id: &str, grants: &Grants) -> Result<()> {
        self.send_frame(&json!({
            "t": "grants",
            "plugin": plugin_id,
            "grants": grants,
        }))
    }

    /// Pushes updated preference snapshots for `zhw`'s native `prefs` read cache.
    pub fn push_prefs(&mut self, plugin_id: &str, defaults: &Value, user: &Value) -> Result<()> {
        self.send_frame(&json!({
            "t": "prefs",
            "plugin": plugin_id,
            "defaults": defaults,
            "user": user,
        }))
    }

    /// Unloads a plugin from `zhw`.
    pub fn unload_plugin(&mut self, plugin_id: &str) -> Result<WireResult> {
        let id = self.alloc_id();
        self.send_frame(&json!({ "t": "unload", "id": id, "plugin": plugin_id }))?;
        self.wait_reply(id, None)
    }

    /// Requests a clean shutdown of the `zhw` child process.
    pub fn shutdown(mut self) {
        let _ = self.send_frame(&json!({ "t": "exit" }));
        let _ = self.child.wait();
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn send_frame(&mut self, frame: &Value) -> Result<()> {
        let mut line = serde_json::to_string(frame)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes())?;
        self.stdin.flush()?;
        Ok(())
    }

    fn read_frame(&mut self) -> Result<Value> {
        let mut line = String::new();
        let mut framer = NdjsonFramer::new(self.max_frame_bytes);
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line)?;
            if n == 0 {
                bail!("zhw stdout closed unexpectedly");
            }
            for framed in framer.push(line.as_bytes()) {
                match framed {
                    zn_plugin_sup::FramedLine::Line(s) => {
                        if s.trim().is_empty() {
                            continue;
                        }
                        return serde_json::from_str(&s)
                            .with_context(|| format!("malformed NDJSON from zhw: {s}"));
                    }
                    zn_plugin_sup::FramedLine::TooLong { byte_len, .. } => {
                        bail!("zhw emitted oversized frame ({byte_len} bytes)");
                    }
                }
            }
        }
    }

    fn wait_reply(
        &mut self,
        expected_id: u64,
        dispatcher: Option<&dyn ComponentImportDispatcher>,
    ) -> Result<WireResult> {
        loop {
            let msg = self.read_frame()?;
            match msg.get("t").and_then(Value::as_str).unwrap_or("") {
                "reply" if msg.get("id").and_then(Value::as_u64) == Some(expected_id) => {
                    let res: WireResult = serde_json::from_value(msg["result"].clone())
                        .context("invalid WireResult in zhw reply")?;
                    return Ok(res);
                }
                "import" => {
                    let import_id = msg.get("id").and_then(Value::as_u64).unwrap_or(0);
                    let plugin = msg.get("plugin").and_then(Value::as_str).unwrap_or("");
                    let iface = msg.get("iface").and_then(Value::as_str).unwrap_or("");
                    let func = msg.get("fn").and_then(Value::as_str).unwrap_or("");
                    let args = msg
                        .get("args")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let wire_res = match dispatcher {
                        Some(d) => match d.call_import(plugin, iface, func, &args) {
                            Ok(v) => WireResult::Ok(v),
                            Err(ComponentImportError::Wit(payload)) => {
                                WireResult::Err(WireError::Wit { payload })
                            }
                            Err(ComponentImportError::Trap(message)) => {
                                WireResult::Err(WireError::Internal { message })
                            }
                        },
                        None => WireResult::Err(WireError::Wit {
                            payload: json!({
                                "tag": "unavailable",
                                "val": format!("no host import dispatcher for {iface}#{func}")
                            }),
                        }),
                    };
                    let reply_line =
                        encode_rpc_message("import-reply", Some(import_id), &wire_res)
                            .map_err(|e| anyhow::anyhow!("encode import-reply failed: {e}"))?;
                    self.stdin.write_all(reply_line.as_bytes())?;
                    self.stdin.flush()?;
                }
                // Heartbeats, log batches, waiting counters, and timers are advisory notifications.
                _ => {}
            }
        }
    }
}

impl Drop for ZhwBridge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn default_cwasm_cache_dir() -> PathBuf {
    if let Some(dir) = zn_base::util::platform_dirs::data_dir_override() {
        return dir.join("zotero-next").join("wasm-cache");
    }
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

#[cfg(test)]
mod tests {
    use wasm_encoder::{
        CodeSection, CustomSection, EntityType, ExportKind, ExportSection, Function,
        FunctionSection, ImportSection, Instruction as I, Module as CoreModule, TypeSection,
        ValType,
    };
    use wit_component::{ComponentEncoder, StringEncoding, metadata};
    use wit_parser::{Resolve, UnresolvedPackageGroup};

    use super::*;

    struct NothingWired;

    impl ComponentImportDispatcher for NothingWired {
        fn call_import(
            &self,
            _plugin_id: &str,
            _iface: &str,
            _func: &str,
            _args: &[Value],
        ) -> std::result::Result<Value, ComponentImportError> {
            Err(ComponentImportError::unavailable("not wired"))
        }
    }

    #[test]
    fn an_unwired_import_without_a_result_does_not_trap() {
        let mut resolve = Resolve::new();
        let group = UnresolvedPackageGroup::parse(
            "probe.wit",
            "package test:probe@0.1.0;\ninterface host { count: func() -> u32; }\n\
             interface guest { run: func() -> u32; }\nworld w { import host; export guest; }\n",
        )
        .unwrap();
        let package = resolve.push_group(group).unwrap();
        let world = resolve.select_world(&[package], Some("w")).unwrap();
        let types_section =
            metadata::encode(&resolve, world, StringEncoding::UTF8, None, false).unwrap();

        // `run` returns what the imported `count` answered.
        let mut module = CoreModule::new();
        let mut types = TypeSection::new();
        types.ty().function([], [ValType::I32]);
        module.section(&types);
        let mut imports = ImportSection::new();
        imports.import("test:probe/host@0.1.0", "count", EntityType::Function(0));
        module.section(&imports);
        let mut functions = FunctionSection::new();
        functions.function(0);
        module.section(&functions);
        let mut exports = ExportSection::new();
        exports.export("test:probe/guest@0.1.0#run", ExportKind::Func, 1);
        module.section(&exports);
        let mut code = CodeSection::new();
        let mut run = Function::new([]);
        run.instruction(&I::Call(0));
        run.instruction(&I::End);
        code.function(&run);
        module.section(&code);
        module.section(&CustomSection {
            name: "component-type:w".into(),
            data: types_section.as_slice().into(),
        });
        let bytes = ComponentEncoder::default()
            .module(&module.finish())
            .unwrap()
            .validate(true)
            .encode()
            .unwrap();

        let engine = WasmSandboxEngine::new().unwrap();
        let comp = Component::new(engine.engine(), &bytes).unwrap();
        let mut handle = engine
            .instantiate_component(
                "probe",
                &comp,
                SandboxPolicy::default(),
                Arc::new(NothingWired),
            )
            .unwrap();
        for _ in 0..2 {
            let result = handle.call_export("test:probe/guest", "run", &[]);
            assert!(
                matches!(&result, WireResult::Ok(v) if *v == json!(0)),
                "{result:?}"
            );
        }
    }
}
