//! WebAssembly (`wasm32-unknown-unknown`) counterpart for `plugins`.
//!
//! Exposes the exact same public types and `PluginHostRuntime` method surface used by
//! `zn-ui-state`, `zn-ui-chrome`, and `zn-ui-itempane` without Wasmtime or filesystem I/O.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zn_plugin_sup::{
    ApprovalDiff, DeclaredPermissions, Grants, NetHostMatch, PermissionState, PluginManifest,
    PromptGroup, WireError, WireResult,
};

use crate::host_bridge::PluginHostContext;
use crate::plugin_ui::{
    PluginMcpToolDef, PluginReaderHookEvent, PluginUiAction, PluginUiTree, WitMcpToolDef, WitUiTree,
};
use crate::sandbox::{ComponentImportError, WasmArtifactKind, WasmSandboxEngine};
use crate::web_extractor::{
    WebDetectReport, WebExtractBestReport, WebExtractFailure, WebExtractInput, WebExtractedItem,
    WebExtractorHandler, WebExtractorRegistration, WEB_EXTRACTOR_EXTRACT_FN,
};

/// Maximum user-set preference keys per plugin (`lifecycle.wit`).
pub const MAX_PREF_KEYS: usize = 1_000;
/// Maximum UTF-8 byte length for a text preference value (`lifecycle.wit`).
pub const MAX_PREF_TEXT_BYTES: usize = 64 * 1024;

/// Kind of UI or service extension contributed by a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContributionKind {
    Command,
    Menu,
    ItemPaneSection,
    Column,
    PreferencePane,
    ReaderButton,
    ReaderEvent,
    UriScheme,
    McpTool,
}

/// Static (manifest-declared) or dynamically registered plugin contribution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginContribution {
    pub plugin_id: String,
    pub kind: ContributionKind,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_l10n: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accelerator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

/// One preference entry returned by `prefs.get-all` (`lifecycle.wit` `record pref-entry`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPrefEntry {
    pub key: String,
    pub value: Value,
    pub user_set: bool,
}

/// User-facing summary of a discovered plugin and its evaluated permission tiers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub world: String,
    pub permissions: Vec<PromptGroup>,
    pub declared_permissions: DeclaredPermissions,
    pub aot_cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwasm_path: Option<PathBuf>,
    pub plugin_dir: PathBuf,
    pub is_sample: bool,
    /// Required permissions not approved yet (same field as the desktop runtime's summary).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_approval: Vec<String>,
}

/// Detailed Wasm inspection of a plugin's `.wasm` component or core module.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmInspection {
    pub plugin_id: String,
    pub wasm_path: PathBuf,
    pub size_bytes: u64,
    pub kind: WasmArtifactKind,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
    pub aot_cached: bool,
}

/// Browser-WASM counterpart for `PluginHostRuntime` (no nested Wasmtime or filesystem discovery).
pub struct PluginHostRuntime {
    sandbox: WasmSandboxEngine,
    host_context: Option<PluginHostContext>,
    runtime_contributions: Vec<PluginContribution>,
}

impl std::fmt::Debug for PluginHostRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHostRuntime")
            .field("plugin_count", &0usize)
            .field("sandbox_initialized", &false)
            .finish()
    }
}

impl PluginHostRuntime {
    pub fn empty() -> Self {
        Self {
            sandbox: WasmSandboxEngine::new().expect("wasm32 stub sandbox"),
            host_context: None,
            runtime_contributions: Vec::new(),
        }
    }

    pub fn discover() -> Self {
        Self::empty()
    }

    pub fn discover_with_options(
        _roots: &[(PathBuf, bool)],
        _cache_dir: PathBuf,
        _state_file: Option<PathBuf>,
    ) -> Result<Self> {
        Ok(Self::empty())
    }

    pub fn is_sandbox_initialized(&self) -> bool {
        false
    }

    /// Plugins do not run in the browser edition, so no plugin opens a file type there.
    pub fn list_document_formats(&self) -> Vec<crate::document_format::DocumentFormatRegistration> {
        Vec::new()
    }

    pub fn publish_document_formats(&mut self) {}

    pub fn zhw_binary_path() -> Option<PathBuf> {
        None
    }

    pub fn sandbox(&self) -> &WasmSandboxEngine {
        &self.sandbox
    }

    pub fn set_host_context(&mut self, ctx: PluginHostContext) {
        self.host_context = Some(ctx);
    }

    pub fn host_context(&self) -> Option<PluginHostContext> {
        self.host_context.clone()
    }

    pub fn call_host_import(
        &self,
        _plugin_id: &str,
        iface: &str,
        func: &str,
        _args: &[Value],
    ) -> std::result::Result<Value, ComponentImportError> {
        Err(ComponentImportError::unavailable(format!(
            "plugin host import zinc:plugin/{iface}#{func} is unavailable on wasm32"
        )))
    }

    pub fn start_enabled_plugins(&mut self) -> Vec<(String, Result<WireResult>)> {
        Vec::new()
    }

    pub fn list_plugins(&self) -> Vec<PluginSummary> {
        Vec::new()
    }

    pub fn get_plugin(&self, _id: &str) -> Option<PluginSummary> {
        None
    }

    pub fn manifest(&self, _id: &str) -> Option<&PluginManifest> {
        None
    }

    pub fn set_enabled(&mut self, id: &str, _enabled: bool) -> Result<bool> {
        bail!("unknown plugin id: {id}")
    }

    pub fn install_plugin_from_path(&mut self, _source: &Path) -> Result<PluginSummary> {
        bail!("plugin installation is unavailable on wasm32")
    }

    pub fn uninstall_plugin(&mut self, id: &str) -> Result<String> {
        bail!("unknown plugin id: {id}")
    }

    pub fn grants(&self, _id: &str) -> Option<Grants> {
        None
    }

    pub fn set_grants(&mut self, id: &str, _grants: Grants) -> Result<()> {
        bail!("unknown plugin id: {id}")
    }

    pub fn grant_permission(&mut self, id: &str, _perm_id: &str) -> Result<()> {
        bail!("unknown plugin id: {id}")
    }

    pub fn revoke_permission(&mut self, id: &str, _perm_id: &str) -> Result<()> {
        bail!("unknown plugin id: {id}")
    }

    pub fn check_permission(&self, _id: &str, _perm_id: &str) -> PermissionState {
        PermissionState::Undeclared
    }

    pub fn require_permission(&self, id: &str, _perm_id: &str) -> Result<(), String> {
        Err(format!("unknown plugin id: {id}"))
    }

    pub fn check_net_host(&self, id: &str, _url: &str) -> Result<NetHostMatch, String> {
        Err(format!("unknown plugin id: {id}"))
    }

    pub fn list_permission_states(&self, _id: &str) -> Vec<(String, PermissionState)> {
        Vec::new()
    }

    pub fn diff_upgrade_permissions(
        &self,
        id: &str,
        _next_manifest: &PluginManifest,
    ) -> Result<ApprovalDiff> {
        bail!("unknown plugin id: {id}")
    }

    pub fn get_pref(&self, _id: &str, _key: &str) -> Option<Value> {
        None
    }

    pub fn has_user_pref(&self, _id: &str, _key: &str) -> bool {
        false
    }

    pub fn get_all_prefs(&self, _id: &str, _prefix: Option<&str>) -> Vec<PluginPrefEntry> {
        Vec::new()
    }

    pub fn set_pref(&mut self, id: &str, _key: &str, _value: Value) -> Result<(), String> {
        Err(format!("unknown plugin id: {id}"))
    }

    pub fn set_many_prefs(&mut self, id: &str, _entries: &[(String, Value)]) -> Result<(), String> {
        Err(format!("unknown plugin id: {id}"))
    }

    pub fn clear_pref(&mut self, id: &str, _key: &str) -> Result<(), String> {
        Err(format!("unknown plugin id: {id}"))
    }

    pub fn reset_prefs(
        &mut self,
        id: &str,
        _prefix: Option<&str>,
        _except: &[String],
    ) -> Result<(), String> {
        Err(format!("unknown plugin id: {id}"))
    }

    pub fn precompile_plugin(&mut self, id: &str) -> Result<PathBuf> {
        bail!("WASM plugin precompilation is unavailable on wasm32 (plugin '{id}')")
    }

    pub fn start_plugin(&mut self, id: &str) -> Result<WireResult> {
        bail!("WASM plugin execution is unavailable on wasm32 (plugin '{id}')")
    }

    pub fn stop_plugin(&mut self, id: &str) -> Result<()> {
        self.runtime_contributions.retain(|c| c.plugin_id != id);
        Ok(())
    }

    pub fn call_component_export(
        &mut self,
        id: &str,
        _iface: &str,
        _func: &str,
        _args: &[Value],
    ) -> Result<WireResult> {
        Ok(WireResult::Err(WireError::NotLoaded {
            plugin: id.to_owned(),
        }))
    }

    pub fn register_contribution(&mut self, contribution: PluginContribution) {
        self.runtime_contributions.push(contribution);
    }

    pub fn contributions(&self) -> Vec<PluginContribution> {
        self.runtime_contributions.clone()
    }

    pub fn inspect_wasm(&self, id: &str) -> Result<WasmInspection> {
        bail!("WASM plugin inspection is unavailable on wasm32 (plugin '{id}')")
    }

    pub fn wit_ui_tree(&self, _plugin_id: &str, _surface: &str) -> Option<&WitUiTree> {
        None
    }

    pub fn render_ui_tree(
        &mut self,
        plugin_id: &str,
        _surface: &str,
        _context: Option<Value>,
    ) -> Result<PluginUiTree, String> {
        Err(format!("unknown plugin id: {plugin_id}"))
    }

    pub fn invoke_ui_action(&mut self, action: PluginUiAction) -> Result<PluginUiTree, String> {
        Err(format!("unknown plugin id: {}", action.plugin_id))
    }

    pub fn dispatch_reader_event(&self, _event: &PluginReaderHookEvent) -> Vec<String> {
        Vec::new()
    }

    pub fn is_mcp_exposed(&self, _id: &str) -> bool {
        false
    }

    pub fn set_mcp_exposed(&mut self, id: &str, _exposed: bool) -> Result<bool> {
        bail!("unknown plugin id: {id}")
    }

    pub fn register_mcp_tool(
        &mut self,
        plugin_id: &str,
        _tool: WitMcpToolDef,
    ) -> Result<(), String> {
        Err(format!("unknown plugin id: {plugin_id}"))
    }

    pub fn unregister_mcp_tool(&mut self, plugin_id: &str, _name: &str) -> Result<(), String> {
        Err(format!("unknown plugin id: {plugin_id}"))
    }

    pub fn list_mcp_tools(&self) -> Vec<PluginMcpToolDef> {
        Vec::new()
    }

    pub fn list_wit_mcp_tools(&self, _require_exposure_switch: bool) -> Vec<WitMcpToolDef> {
        Vec::new()
    }

    pub fn list_exposed_mcp_tools(&self) -> Vec<(String, WitMcpToolDef)> {
        Vec::new()
    }

    pub fn invoke_exposed_mcp_tool(
        &mut self,
        prefixed_name: &str,
        _args: Value,
    ) -> Result<Value, String> {
        Err(format!(
            "not-found: exposed MCP tool '{prefixed_name}' not found"
        ))
    }

    pub fn invoke_mcp_tool(
        &mut self,
        plugin_id: &str,
        _tool_name: &str,
        _args: Value,
    ) -> Result<Value, String> {
        Err(format!("not-found: unknown plugin id '{plugin_id}'"))
    }

    pub fn register_web_extractor_handler(
        &mut self,
        _plugin_id: impl Into<String>,
        _handler: Box<dyn WebExtractorHandler>,
    ) {
    }

    pub fn unregister_web_extractor_handler(&mut self, _plugin_id: &str) -> bool {
        false
    }

    pub fn plugin_has_web_extractor(&self, _plugin_id: &str) -> bool {
        false
    }

    pub fn list_web_extractors(&self) -> Vec<WebExtractorRegistration> {
        Vec::new()
    }

    pub fn detect_web_extractors(&mut self, _input: &WebExtractInput) -> WebDetectReport {
        WebDetectReport::default()
    }

    pub fn detect_web_extractors_with_timeout(
        &mut self,
        _input: &WebExtractInput,
        _deadline_ms: u64,
    ) -> WebDetectReport {
        WebDetectReport::default()
    }

    pub fn detect_web_with_plugin(
        &mut self,
        _plugin_id: &str,
        _input: &WebExtractInput,
    ) -> Result<Option<crate::web_extractor::WebDetectResult>, WebExtractFailure> {
        Ok(None)
    }

    pub fn detect_web_with_plugin_timeout(
        &mut self,
        plugin_id: &str,
        input: &WebExtractInput,
        _deadline_ms: u64,
    ) -> Result<Option<crate::web_extractor::WebDetectResult>, WebExtractFailure> {
        self.detect_web_with_plugin(plugin_id, input)
    }

    pub fn extract_web_with_plugin(
        &mut self,
        plugin_id: &str,
        _input: &WebExtractInput,
    ) -> Result<Vec<WebExtractedItem>, WebExtractFailure> {
        Err(WebExtractFailure {
            plugin_id: plugin_id.to_owned(),
            phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
            message: format!("web-extractor is unavailable on wasm32 (plugin '{plugin_id}')"),
            timed_out: false,
        })
    }

    pub fn extract_web_with_plugin_timeout(
        &mut self,
        plugin_id: &str,
        input: &WebExtractInput,
        _deadline_ms: u64,
    ) -> Result<Vec<WebExtractedItem>, WebExtractFailure> {
        self.extract_web_with_plugin(plugin_id, input)
    }

    pub fn extract_web_best(&mut self, _input: &WebExtractInput) -> WebExtractBestReport {
        WebExtractBestReport::default()
    }

    pub fn extract_web_best_with_timeout(
        &mut self,
        _input: &WebExtractInput,
        _detect_deadline_ms: u64,
        _extract_deadline_ms: u64,
    ) -> WebExtractBestReport {
        WebExtractBestReport::default()
    }
}
