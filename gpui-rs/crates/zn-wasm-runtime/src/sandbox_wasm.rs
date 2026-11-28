//! WebAssembly (`wasm32-unknown-unknown`) counterpart for `sandbox`.
//!
//! Exposes the portable sandbox policy, error, identifier-casing, and stub handle types
//! without requiring Wasmtime or subprocess support.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zn_plugin_sup::{Grants, WireError, WireResult};

use crate::io_bridge::import_text_auto;
use crate::translators::TranslatorMeta;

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

/// Execution policy enforced on every sandboxed Wasm store.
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

/// Store-local state attached to a sandbox invocation.
#[derive(Debug, Clone)]
pub struct SandboxState {
    pub policy: SandboxPolicy,
    pub logs: Vec<String>,
}

impl SandboxState {
    pub fn from_policy(policy: SandboxPolicy) -> Self {
        Self {
            policy,
            logs: Vec::new(),
        }
    }
}

/// Result of running a translator inside the sandbox runtime.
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
    /// Typed WIT `types.error` variant (e.g. `{"tag":"permission-denied","val":"library.read"}`).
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

/// Stub component instance handle on `wasm32-unknown-unknown` (no nested Wasmtime host).
#[derive(Debug)]
pub struct ComponentInstanceHandle {
    plugin_id: String,
}

impl ComponentInstanceHandle {
    pub fn exported_functions(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    pub fn has_export(&self, _iface: &str, _func: &str) -> bool {
        false
    }

    pub fn call_export(&mut self, iface: &str, func_name: &str, _args: &[Value]) -> WireResult {
        let _ = &self.plugin_id;
        WireResult::Err(WireError::NoSuchExport {
            iface: short_iface_name(iface),
            func: camel_case(func_name),
        })
    }
}

/// Stub sandbox engine on `wasm32-unknown-unknown`.
#[derive(Debug, Clone)]
pub struct WasmSandboxEngine {
    policy: SandboxPolicy,
}

impl WasmSandboxEngine {
    pub fn new() -> Result<Self> {
        Self::with_policy(SandboxPolicy::default())
    }

    pub fn with_policy(policy: SandboxPolicy) -> Result<Self> {
        Ok(Self { policy })
    }

    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    pub fn increment_epoch(&self) {}

    pub fn check_host_access(&self, url: &str) -> Result<()> {
        if !self.policy.allow_network {
            bail!("sandbox policy forbids outbound network access to {url}");
        }
        let _ = zn_plugin_sup::match_net_host(&self.policy.allowed_hosts, url)
            .ok_or_else(|| anyhow::anyhow!("sandbox policy denied host for URL: {url}"))?;
        Ok(())
    }

    pub fn detect_wasm_kind(wasm_bytes: &[u8]) -> Result<WasmArtifactKind> {
        if wasm_bytes.len() < 8 || &wasm_bytes[0..4] != b"\0asm" {
            bail!("invalid WebAssembly binary: missing \\0asm magic header");
        }
        if wasm_bytes[6] == 0x01 && wasm_bytes[7] == 0x00 {
            Ok(WasmArtifactKind::Component)
        } else {
            Ok(WasmArtifactKind::Module)
        }
    }

    pub fn precompile_and_cache(
        &self,
        _wasm_bytes: &[u8],
        _cache_path: &Path,
    ) -> Result<PrecompileArtifact> {
        bail!("Wasmtime AOT precompilation is unavailable on wasm32")
    }

    pub fn find_translator_wasm() -> Option<PathBuf> {
        None
    }

    pub fn has_translator_wasm(&self) -> bool {
        false
    }

    pub fn run_translator_js(
        &self,
        translator: &TranslatorMeta,
        _url: &str,
        document_or_input: &str,
    ) -> Result<TranslatorExecResult> {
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
            "Wasmtime translator execution is unavailable on wasm32 for '{}'",
            translator.label
        )
    }
}

/// Converts a kebab-case identifier to camelCase (`"get-item"` -> `"getItem"`).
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

/// Converts a camelCase identifier to kebab-case (`"getItem"` -> `"get-item"`).
pub fn kebab_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Strips a trailing `@semver` suffix from a WIT interface name.
pub fn strip_iface_version(name: &str) -> String {
    match name.find('@') {
        Some(i) => name[..i].to_owned(),
        None => name.to_owned(),
    }
}

/// Returns the short interface name (`"zinc:plugin/library@0.1.0"` -> `"library"`).
pub fn short_iface_name(name: &str) -> String {
    let stripped = strip_iface_version(name);
    stripped
        .rsplit_once('/')
        .map(|(_, tail)| tail)
        .unwrap_or(&stripped)
        .to_owned()
}

/// Resource ID lookup table used during component-value conversion.
pub struct ResIds<'a> {
    pub iface: &'a str,
    pub ids: &'a HashMap<String, u32>,
}

/// Version metadata reported by an out-of-process `zhw` binary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZhwVersionInfo {
    pub version: String,
    pub wasmtime: String,
    pub os: String,
    pub arch: String,
    pub opt: String,
    pub cache_key: String,
}

/// Stub out-of-process `zhw` bridge on `wasm32-unknown-unknown` (no subprocesses).
#[derive(Debug)]
pub struct ZhwBridge {
    native_interfaces: Vec<String>,
}

impl ZhwBridge {
    pub fn find_binary() -> Option<PathBuf> {
        None
    }

    pub fn probe_version(_zhw_path: &Path) -> Result<ZhwVersionInfo> {
        bail!("zhw subprocess bridge is unavailable on wasm32")
    }

    pub fn spawn(_zhw_path: &Path, _max_memory_mb: usize) -> Result<Self> {
        bail!("zhw subprocess bridge is unavailable on wasm32")
    }

    pub fn native_interfaces(&self) -> &[String] {
        &self.native_interfaces
    }

    pub fn load_plugin(
        &mut self,
        _plugin_id: &str,
        _wasm_path: &Path,
        _cwasm_path: Option<&Path>,
        _grants: &Grants,
    ) -> Result<WireResult> {
        bail!("zhw subprocess bridge is unavailable on wasm32")
    }

    pub fn call_export(
        &mut self,
        _plugin_id: &str,
        _iface: &str,
        _func: &str,
        _args: &[Value],
        _dispatcher: Option<&Arc<dyn ComponentImportDispatcher>>,
    ) -> Result<WireResult> {
        bail!("zhw subprocess bridge is unavailable on wasm32")
    }

    pub fn update_grants(&mut self, _plugin_id: &str, _grants: &Grants) -> Result<()> {
        bail!("zhw subprocess bridge is unavailable on wasm32")
    }

    pub fn push_prefs(
        &mut self,
        _plugin_id: &str,
        _defaults: &Value,
        _user: &Value,
    ) -> Result<()> {
        bail!("zhw subprocess bridge is unavailable on wasm32")
    }

    pub fn unload_plugin(&mut self, _plugin_id: &str) -> Result<WireResult> {
        bail!("zhw subprocess bridge is unavailable on wasm32")
    }

    pub fn shutdown(self) {}
}
