//! Zinc WASM Plugin Host (`PluginHostRuntime`) built on Wasmtime 50.0.2 and `zn-plugin-sup`.
//!
//! Achieves `zinc:plugin@0.1.0` WIT contract parity with the Bun AOT plugin host
//! (`plugin-host` + `plugin-host-wasmtime` / `zhw`):
//! - Discovers plugins in `%APPDATA%\zotero-next\plugins` (plus, in debug builds, the workspace
//!   `plugin-api/samples`) using the canonical `manifest.json` schema. Packages of the old build's
//!   `%APPDATA%\zotero-next-gpui\plugins` are copied in once.
//! - Evaluates & enforces risk-tiered permissions and `net.hosts` rules via `zn-plugin-sup`
//!   (`grants.json`, `evaluate_permission_check`, `permission_state`, `match_net_host`).
//! - Persists per-plugin user preferences atomically in `prefs/<id>.json` following `lifecycle.wit`
//!   rules (defaults never written to disk, type-locked to `default_prefs`, 1000-key / 64 KiB caps).
//! - Precompiles `.wasm` components/modules to host-managed `.cwasm` AOT cache files.
//! - Executes `zinc:plugin@0.1.0` WebAssembly Components in-process via Wasmtime 50's dynamic
//!   Component Model linker (`ComponentInstanceHandle`), with an optional out-of-process
//!   [`ZhwBridge`] helper when `zhw` is bundled.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wasmtime::component::types::ComponentItem;
use wasmtime::component::Component;
use wasmtime::{Linker, Module};
use zn_plugin_sup::{
    declared_permissions, describe_permissions, diff_install_permissions,
    diff_install_permissions_with_seen, evaluate_permission_check, is_known_capability,
    list_permissions, match_net_host, permission_state, permission_tier, required_ids,
    ApprovalDiff, DeclaredPermissions, Grants, InstallAction, NetHostMatch, PermissionState,
    PluginManifest, PromptGroup, RiskTier, WireError, WireResult,
};

use crate::host_bridge::{
    dispatch_host_import, localizer, is_supported_host_capability, HostCallMeta, PluginHostContext,
};
use crate::host_chat::ChatPrompts;
use crate::host_extend::SharedExtendRegistry;
use crate::host_reader::{dispatch_reader_import, PluginReaderHost};
use crate::host_research::{dispatch_research_import, ResearchHostState, ResearchWorkflowBridge};
use crate::host_ui::{dispatch_ui_import, ConfirmRequest, PluginUiHost};
use crate::plugin_ui::{
    build_manifest_fallback_tree, default_mcp_input_schema, normalize_reader_event_kind,
    prefixed_mcp_tool_name, validate_mcp_tool_def, PluginMcpToolAnnotations, PluginMcpToolDef,
    PluginReaderHookEvent, PluginUiAction, PluginUiNode, PluginUiTree, WitContentUpdate,
    WitMcpToolDef, WitPatchSet, WitRenderResult, WitUiTree, MAX_MCP_TOOLS_PER_PLUGIN,
};
use crate::sandbox::{
    base64_decode, base64_encode, default_cwasm_cache_dir, kebab_case, remaining_call_budget,
    short_iface_name, ComponentImportDispatcher, ComponentImportError, ComponentInstanceHandle,
    SandboxPolicy, WasmArtifactKind, WasmSandboxEngine, ZhwBridge,
};

use crate::document_format::{
    format_cwasm_path, DocumentFormatManifestConfig, DocumentFormatRegistration,
};
use crate::events::{Delivery, LifecycleReason, PluginEvent, PluginEventBus, PrefScope, TimerKind};
use crate::web_extractor::{
    sort_detect_matches, url_patterns_match, wire_result_to_detect,
    wire_result_to_extracted_items, WebDetectMatch, WebDetectReport, WebDetectResult,
    WebExtractBestReport,
    WebExtractFailure, WebExtractInput, WebExtractOutcome, WebExtractedItem,
    WebExtractorHandler, WebExtractorManifestConfig, WebExtractorRegistration,
    DEFAULT_WEB_EXTRACTOR_PRIORITY, MAX_EXTRACTED_ITEMS, WEB_EXTRACTOR_DETECT_FN,
    WEB_EXTRACTOR_EXTRACT_FN, WEB_EXTRACTOR_IFACE, WEB_EXTRACT_DEADLINE_MS,
    WEB_EXTRACT_DETECT_DEADLINE_MS,
};

mod plugin_events;
mod reader_popup;
pub use reader_popup::{
    ReaderPopupAction, ReaderPopupView, is_pdf_selection_popup_listener,
};

pub use plugin_events::{
    install_reason, queue_worker_job, EventOutcome, PluginEventReport, APP_SHUTDOWN_DEADLINE_MS,
    EVENT_CALL_DEADLINE_MS, LIFECYCLE_CALL_DEADLINE_MS, UI_CALL_DEADLINE_MS,
};

mod plugin_install;
pub use plugin_install::PluginInstallPlan;

/// Maximum user-set preference keys per plugin (`lifecycle.wit`).
pub const MAX_PREF_KEYS: usize = 1_000;
/// Maximum UTF-8 byte length for a text preference value (`lifecycle.wit`).
pub const MAX_PREF_TEXT_BYTES: usize = 64 * 1024;
/// Ports always refused to plugin HTTP calls (`lifecycle.wit`: Zinc/Zotero local connector ports).
const FORBIDDEN_LOCAL_PORTS: &[u16] = &[23119, 23120];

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
    /// Risk-tiered permission groups evaluated by `zn_plugin_sup::describe_permissions`.
    pub permissions: Vec<PromptGroup>,
    /// Flat declared capability / net-host / shell-scheme lists from `zn_plugin_sup::declared_permissions`.
    pub declared_permissions: DeclaredPermissions,
    pub aot_cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwasm_path: Option<PathBuf>,
    pub plugin_dir: PathBuf,
    pub is_sample: bool,
    /// Required permissions the user has not approved yet. A plugin with any of these stays off
    /// (`enabled` is false) until `approve_pending_plugin_permissions` allows them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_approval: Vec<String>,
}

/// Detailed Wasmtime inspection of a plugin's `.wasm` component or core module.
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

/// Answers an import before the built-in handlers: `Some(result)` replaces them, `None` lets them run. The arguments are the plugin
/// id, the short interface name (`extend`), the kebab-case function (`register-menu`) and the call's JSON arguments. Test harnesses
/// use it to stub imports (`PluginHostRuntime::set_import_interceptor`).
pub type ImportInterceptor = Arc<
    dyn Fn(&str, &str, &str, &[Value]) -> Option<std::result::Result<Value, ComponentImportError>>
        + Send
        + Sync,
>;

/// One import call a plugin made, recorded while tracing is on (`PluginHostRuntime::set_import_trace`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportTraceEntry {
    pub plugin_id: String,
    /// Short interface name: `extend`, `library`, `log`, ...
    pub iface: String,
    /// Kebab-case function name: `register-menu`, `get-items`, ...
    pub func: String,
    pub args: Vec<Value>,
    /// The value the import returned, or the typed error (`{"tag":..,"val":..}`) / trap text as a string.
    pub result: std::result::Result<Value, Value>,
}

/// Shared host-side state visible to in-process `zinc:plugin@0.1.0` component imports.
#[derive(Default)]
struct SharedImportState {
    grants: HashMap<String, Grants>,
    manifests: HashMap<String, PluginManifest>,
    default_prefs: HashMap<String, BTreeMap<String, Value>>,
    user_prefs: HashMap<String, BTreeMap<String, Value>>,
    plugin_dirs: HashMap<String, PathBuf>,
    data_root: Option<PathBuf>,
    temp_root: Option<PathBuf>,
    prefs_dir: Option<PathBuf>,
    secrets_dir: Option<PathBuf>,
    host_context: Option<PluginHostContext>,
    ui_host: PluginUiHost,
    extend_registry: SharedExtendRegistry,
    chat_prompts: ChatPrompts,
    reader_host: PluginReaderHost,
    research_host: ResearchHostState,
    runtime_contributions: Vec<PluginContribution>,
    runtime_mcp_tools: HashMap<String, BTreeMap<String, WitMcpToolDef>>,
    removed_static_mcp_tools: HashMap<String, HashSet<String>>,
    static_mcp_tools: HashMap<String, Vec<WitMcpToolDef>>,
    reader_subscriptions: HashMap<String, Vec<String>>,
    /// Event subscriptions, timers, failures and queued events of the running plugins.
    event_bus: Arc<Mutex<PluginEventBus>>,
    /// Stubs for imports (see [`ImportInterceptor`]); `None` runs the built-in handlers only.
    import_interceptor: Option<ImportInterceptor>,
    /// Calls recorded since tracing was switched on; `None` while it is off.
    import_trace: Option<Vec<ImportTraceEntry>>,
}

struct InProcessHostDispatcher {
    state: Arc<Mutex<SharedImportState>>,
}

impl InProcessHostDispatcher {
    fn check_cap(
        st: &SharedImportState,
        plugin_id: &str,
        cap: &str,
    ) -> std::result::Result<(), ComponentImportError> {
        let granted = st
            .grants
            .get(plugin_id)
            .map(flatten_grants)
            .unwrap_or_default();
        if evaluate_permission_check(&granted, cap) {
            Ok(())
        } else {
            Err(ComponentImportError::permission_denied(cap))
        }
    }
}

impl ComponentImportDispatcher for InProcessHostDispatcher {
    fn call_import(
        &self,
        plugin_id: &str,
        iface: &str,
        func: &str,
        args: &[Value],
    ) -> std::result::Result<Value, ComponentImportError> {
        let (interceptor, tracing) = match self.state.lock() {
            Ok(st) => (st.import_interceptor.clone(), st.import_trace.is_some()),
            Err(_) => (None, false),
        };
        if interceptor.is_none() && !tracing {
            return self.dispatch_import(plugin_id, iface, func, args);
        }
        let sh = short_iface_name(iface);
        let fk = kebab_case(func);
        let result = match interceptor.and_then(|f| f(plugin_id, &sh, &fk, args)) {
            Some(stubbed) => stubbed,
            None => self.dispatch_import(plugin_id, iface, func, args),
        };
        if let Ok(mut st) = self.state.lock() {
            if let Some(trace) = st.import_trace.as_mut() {
                trace.push(ImportTraceEntry {
                    plugin_id: plugin_id.to_owned(),
                    iface: sh,
                    func: fk,
                    args: args.to_vec(),
                    result: match &result {
                        Ok(v) => Ok(v.clone()),
                        Err(ComponentImportError::Wit(v)) => Err(v.clone()),
                        Err(ComponentImportError::Trap(msg)) => Err(Value::String(msg.clone())),
                    },
                });
            }
        }
        result
    }

    fn drop_resource(&self, plugin_id: &str, iface: &str, resource: &str, rep: u32) {
        if short_iface_name(iface) == "net" && resource == "body-reader" {
            let ctx = self
                .state
                .lock()
                .ok()
                .and_then(|st| st.host_context.clone());
            if let Some(ctx) = ctx {
                ctx.drop_stream_resource(plugin_id, rep);
            }
        }
    }
}

impl InProcessHostDispatcher {
    /// The built-in handlers: UI and extend registries, the host bridge (library, net, secrets, ...) and the state arms below.
    fn dispatch_import(
        &self,
        plugin_id: &str,
        iface: &str,
        func: &str,
        args: &[Value],
    ) -> std::result::Result<Value, ComponentImportError> {
        let sh = short_iface_name(iface);
        let fk = kebab_case(func);
        if sh == "research" {
            let research_host = self
                .state
                .lock()
                .map_err(|_| ComponentImportError::Trap("host import state poisoned".to_owned()))?
                .research_host
                .clone();
            if let Some(value) = dispatch_research_import(&research_host, plugin_id, &fk, args)? {
                return Ok(value);
            }
        }
        if sh == "chat" {
            let (prompts, dir, locale) = {
                let st = self.state.lock().map_err(|_| {
                    ComponentImportError::Trap("host import state poisoned".to_owned())
                })?;
                (
                    st.chat_prompts.clone(),
                    st.plugin_dirs.get(plugin_id).cloned(),
                    st.host_context.as_ref().map(PluginHostContext::current_locale),
                )
            };
            let localize = localizer(dir.as_deref(), locale.as_deref().unwrap_or("en-US"));
            return prompts.call(plugin_id, &fk, args, localize);
        }
        if sh == "ui" || sh == "extend" || sh == "reader" {
            let (ui_host, extend_registry, reader_host, capabilities) = {
                let st = self.state.lock().map_err(|_| {
                    ComponentImportError::Trap("host import state poisoned".to_owned())
                })?;
                (
                    st.ui_host.clone(),
                    st.extend_registry.clone(),
                    st.reader_host.clone(),
                    st.grants
                        .get(plugin_id)
                        .map(flatten_grants)
                        .unwrap_or_default(),
                )
            };
            let has_permission =
                |capability: &str| evaluate_permission_check(&capabilities, capability);
            if sh == "ui" {
                if let Some(value) =
                    dispatch_ui_import(&ui_host, plugin_id, &fk, args, &has_permission)?
                {
                    return Ok(value);
                }
            } else if sh == "extend" {
                if let Some(result) = extend_registry.call(plugin_id, &fk, args, &has_permission) {
                    return result;
                }
            } else if let Some(value) =
                dispatch_reader_import(&reader_host, plugin_id, &fk, args, &has_permission)?
            {
                return Ok(value);
            }
        }

        // Route live host-bridge interfaces outside the SharedImportState mutex so DB / HTTP /
        // citeproc / filesystem I/O never holds the shared state lock.
        let is_host_bridge_call = matches!(
            sh.as_str(),
            "library"
                | "attachments"
                | "fulltext"
                | "schema"
                | "cite"
                | "translate"
                | "annotations"
                | "clipboard"
                | "shell"
                | "secrets"
                | "l10n"
                | "net"
        );

        if is_host_bridge_call {
            let (mut ctx, grants, manifest, plugin_dir, fallback_secrets_dir, ui_host) = {
                let mut st = self.state.lock().map_err(|_| {
                    ComponentImportError::Trap("host import state poisoned".to_owned())
                })?;
                if st.host_context.is_none() {
                    let mut default_ctx = PluginHostContext::in_memory();
                    if default_ctx.secrets_dir.is_none() {
                        default_ctx.secrets_dir = st.secrets_dir.clone();
                    }
                    st.host_context = Some(default_ctx);
                }
                (
                    st.host_context
                        .clone()
                        .unwrap_or_else(PluginHostContext::in_memory),
                    st.grants.get(plugin_id).cloned(),
                    st.manifests.get(plugin_id).cloned(),
                    st.plugin_dirs.get(plugin_id).cloned(),
                    st.secrets_dir.clone(),
                    st.ui_host.clone(),
                )
            };
            if sh == "clipboard" && fk == "read" && ctx.clipboard_confirm_handler.is_none() {
                let name = manifest.as_ref().map_or_else(|| plugin_id.to_owned(), |m| m.name.clone());
                ctx = ctx.with_clipboard_confirm_handler(move |plugin| {
                    let question = ConfirmRequest {
                        title: "Let this plugin read what you copied?".to_owned(),
                        message: format!(
                            "{name} wants to read the clipboard. If you allow it, it can do so until you close Zinc, while a Zinc window is in front."
                        ),
                        accept_label: Some("Allow".to_owned()),
                        cancel_label: Some("Don't allow".to_owned()),
                        destructive: false,
                        checkbox_label: None,
                    };
                    ui_host.confirm(plugin, question).0
                });
            }
            let meta = HostCallMeta {
                plugin_id,
                grants: grants.as_ref(),
                manifest: manifest.as_ref(),
                plugin_dir: plugin_dir.as_deref(),
                fallback_secrets_dir: fallback_secrets_dir.as_deref(),
            };
            if let Some(val) = dispatch_host_import(&ctx, &meta, &sh, &fk, args)? {
                return Ok(val);
            }
        }

        let mut st = self
            .state
            .lock()
            .map_err(|_| ComponentImportError::Trap("host import state poisoned".to_owned()))?;

        match (sh.as_str(), fk.as_str()) {
            // ---- log (free, no permission required) ----
            ("log", "write") => {
                let level = args.first().and_then(Value::as_str).unwrap_or("info");
                let msg = args.get(1).and_then(Value::as_str).unwrap_or("");
                forward_plugin_log(plugin_id, level, msg);
                Ok(Value::Null)
            }
            ("log", "write-error") => {
                let msg = args.first().and_then(Value::as_str).unwrap_or("");
                forward_plugin_log(plugin_id, "error", msg);
                Ok(Value::Null)
            }
            ("log", "debug-enabled") => Ok(json!(false)),

            // ---- app (free) ----
            ("app", "get-info") => Ok(json!({
                "name": "Zinc",
                "version": env!("CARGO_PKG_VERSION"),
                "apiVersion": "0.1.0",
                "zoteroVersion": "10.0.0",
                "platform": current_platform_name(),
                "arch": std::env::consts::ARCH,
                "locale": "en-US",
                "timeZone": "UTC",
                "devBuild": cfg!(debug_assertions),
                "features": [
                    "ui.item-pane-section",
                    "extend.menubar",
                    "extend.command-search",
                    "reader.events",
                    "reader.panels"
                ]
            })),
            ("app", "is-ui-ready") => Ok(json!(true)),
            ("app", "wait-ui-ready") => Ok(Value::Null),
            ("app", "main-windows") => Ok(json!([1])),
            ("app", "active-window") => Ok(json!(1)),

            // ---- timers (free): the bus schedules them and the app pump fires them ----
            ("timers", "now") => {
                Ok(json!({ "$big": crate::events::wall_clock_now_ms().to_string() }))
            }
            ("timers", "monotonic-ms") => {
                Ok(json!({ "$big": crate::events::monotonic_now_ms().to_string() }))
            }
            ("timers", "sleep") => {
                let requested = args.first().and_then(Value::as_u64).unwrap_or(0).min(30_000);
                if requested > 0 {
                    // Release SharedImportState before sleeping and clamp to any active call budget.
                    drop(st);
                    let mut wait = std::time::Duration::from_millis(requested);
                    if let Some(budget) = remaining_call_budget() {
                        wait = wait.min(budget);
                    }
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                }
                Ok(Value::Null)
            }
            ("timers", "set-timeout" | "set-interval" | "request-idle") => {
                let kind = match fk.as_str() {
                    "set-timeout" => TimerKind::Timeout,
                    "set-interval" => TimerKind::Interval,
                    _ => TimerKind::Idle,
                };
                let ms = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
                let now = crate::events::monotonic_now_ms();
                let mut bus = st.event_bus.lock().map_err(|_| {
                    ComponentImportError::Trap("plugin event bus poisoned".to_owned())
                })?;
                let id = bus
                    .set_timer(plugin_id, kind, ms, now)
                    .map_err(|err| ComponentImportError::limit_exceeded(err.to_string()))?;
                Ok(json!(id))
            }
            ("timers", "clear") => {
                let id = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.clear_timer(plugin_id, id);
                }
                Ok(Value::Null)
            }

            // ---- prefs (own branch free; get-app requires prefs.app-read) ----
            ("prefs", "get") => {
                let key = args.first().and_then(Value::as_str).unwrap_or("");
                let val = st
                    .user_prefs
                    .get(plugin_id)
                    .and_then(|u| u.get(key))
                    .or_else(|| st.default_prefs.get(plugin_id).and_then(|d| d.get(key)))
                    .and_then(value_to_wit_pref);
                Ok(val.unwrap_or(Value::Null))
            }
            ("prefs", "has-user-value") => {
                let key = args.first().and_then(Value::as_str).unwrap_or("");
                let has = st
                    .user_prefs
                    .get(plugin_id)
                    .is_some_and(|u| u.contains_key(key));
                Ok(json!(has))
            }
            ("prefs", "get-all") => {
                let prefix = args.first().and_then(Value::as_str);
                let defs = st.default_prefs.get(plugin_id);
                let users = st.user_prefs.get(plugin_id);
                let entries = collect_pref_entries(defs, users, prefix);
                let wire: Vec<Value> = entries
                    .into_iter()
                    .filter_map(|e| {
                        let v = value_to_wit_pref(&e.value)?;
                        Some(json!({
                            "key": e.key,
                            "value": v,
                            "userSet": e.user_set,
                        }))
                    })
                    .collect();
                Ok(Value::Array(wire))
            }
            ("prefs", "set") => {
                let key = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing pref key"))?;
                let raw_val = args.get(1).unwrap_or(&Value::Null);
                let val =
                    wit_pref_to_value(raw_val).map_err(ComponentImportError::invalid_argument)?;
                let defs = st.default_prefs.get(plugin_id).cloned().unwrap_or_default();
                let prefs_dir = st.prefs_dir.clone();
                let users = st.user_prefs.entry(plugin_id.to_owned()).or_default();
                validate_pref_write(key, &val, &defs, users)
                    .map_err(|(tag, msg)| ComponentImportError::wit(tag, msg))?;
                let changed = val.clone();
                users.insert(key.to_owned(), val);
                if let Some(dir) = prefs_dir.as_deref() {
                    let _ = persist_plugin_prefs_file(dir, plugin_id, users);
                }
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.enqueue(PluginEvent::pref_changed(
                        Some(plugin_id),
                        key,
                        Some(changed),
                    ));
                }
                Ok(Value::Null)
            }
            ("prefs", "clear") => {
                let key = args.first().and_then(Value::as_str).unwrap_or("");
                let prefs_dir = st.prefs_dir.clone();
                if let Some(users) = st.user_prefs.get_mut(plugin_id) {
                    users.remove(key);
                    if let Some(dir) = prefs_dir.as_deref() {
                        let _ = persist_plugin_prefs_file(dir, plugin_id, users);
                    }
                }
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.enqueue(PluginEvent::pref_changed(Some(plugin_id), key, None));
                }
                Ok(Value::Null)
            }
            ("prefs", "get-app") => {
                Self::check_cap(&st, plugin_id, "prefs.app-read")?;
                Ok(Value::Null)
            }
            ("prefs", "observe") => {
                let scope = match args.first().and_then(Value::as_str) {
                    Some("app") => PrefScope::App,
                    _ => PrefScope::PluginOwn,
                };
                if scope == PrefScope::App {
                    Self::check_cap(&st, plugin_id, "prefs.app-read")?;
                }
                let key = args.get(1).and_then(Value::as_str).unwrap_or("");
                let prefix = args.get(2).and_then(Value::as_bool).unwrap_or(false);
                let mut bus = st.event_bus.lock().map_err(|_| {
                    ComponentImportError::Trap("plugin event bus poisoned".to_owned())
                })?;
                Ok(json!(bus.observe_prefs(plugin_id, scope, key, prefix)))
            }
            ("prefs", "unobserve") => {
                let id = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.unobserve_prefs(plugin_id, id);
                }
                Ok(Value::Null)
            }

            // ---- permissions ----
            ("permissions", "check") => {
                let perm = args.first().and_then(Value::as_str).unwrap_or("");
                let Some(m) = st.manifests.get(plugin_id) else {
                    return Ok(json!("undeclared"));
                };
                let grants = st.grants.get(plugin_id).cloned().unwrap_or_default();
                let state = permission_state(m, &grants, perm);
                Ok(serde_json::to_value(state).unwrap_or_else(|_| json!("undeclared")))
            }
            ("permissions", "list-permissions") => {
                let Some(m) = st.manifests.get(plugin_id) else {
                    return Ok(json!([]));
                };
                let grants = st.grants.get(plugin_id).cloned().unwrap_or_default();
                let list: Vec<Value> = list_permissions(m, &grants)
                    .into_iter()
                    .map(|(id, state)| json!([id, state]))
                    .collect();
                Ok(Value::Array(list))
            }

            // ---- mcp (requires mcp.expose) ----
            ("mcp", "register-tool") => {
                Self::check_cap(&st, plugin_id, "mcp.expose")?;
                let raw = args
                    .first()
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing tool-def"))?;
                let tool = parse_wit_mcp_tool_arg(plugin_id, raw)
                    .map_err(ComponentImportError::invalid_argument)?;
                let static_names: HashSet<String> = st
                    .static_mcp_tools
                    .get(plugin_id)
                    .map(|v| v.iter().map(|t| t.name.clone()).collect())
                    .unwrap_or_default();
                let mine = st
                    .runtime_mcp_tools
                    .entry(plugin_id.to_owned())
                    .or_default();
                let mut total_names: HashSet<String> = static_names;
                total_names.extend(mine.keys().cloned());
                if !total_names.contains(&tool.name)
                    && total_names.len() >= MAX_MCP_TOOLS_PER_PLUGIN
                {
                    return Err(ComponentImportError::limit_exceeded(format!(
                        "at most {MAX_MCP_TOOLS_PER_PLUGIN} tools per plugin"
                    )));
                }
                let name = tool.name.clone();
                mine.insert(name.clone(), tool);
                if let Some(rem) = st.removed_static_mcp_tools.get_mut(plugin_id) {
                    rem.remove(&name);
                }
                Ok(Value::Null)
            }
            ("mcp", "unregister-tool") => {
                Self::check_cap(&st, plugin_id, "mcp.expose")?;
                let name = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing tool name"))?;
                let had_rt = st
                    .runtime_mcp_tools
                    .get_mut(plugin_id)
                    .is_some_and(|m| m.remove(name).is_some());
                let is_static = st
                    .static_mcp_tools
                    .get(plugin_id)
                    .is_some_and(|v| v.iter().any(|t| t.name == name));
                let already_removed = st
                    .removed_static_mcp_tools
                    .get(plugin_id)
                    .is_some_and(|s| s.contains(name));
                if !had_rt && (!is_static || already_removed) {
                    return Err(ComponentImportError::not_found(format!(
                        "tool {name} is not registered"
                    )));
                }
                if is_static {
                    st.removed_static_mcp_tools
                        .entry(plugin_id.to_owned())
                        .or_default()
                        .insert(name.to_owned());
                }
                Ok(Value::Null)
            }
            ("mcp", "list-tools") => {
                Self::check_cap(&st, plugin_id, "mcp.expose")?;
                let tools = effective_wit_mcp_tools(&st, plugin_id);
                let wire: Vec<Value> = tools
                    .into_iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "inputSchema": serde_json::to_string(&t.input_schema).unwrap_or_else(|_| "{}".to_owned()),
                            "outputSchema": t.output_schema.map(|s| serde_json::to_string(&s).unwrap_or_else(|_| "{}".to_owned())),
                            "annotations": {
                                "readOnly": t.annotations.read_only,
                                "destructive": t.annotations.destructive,
                                "idempotent": t.annotations.idempotent,
                            }
                        })
                    })
                    .collect();
                Ok(Value::Array(wire))
            }

            // ---- plugins: lifecycle hooks of every plugin (`events.on-plugin-event`) ----
            ("plugins", "observe-plugins") => {
                Self::check_cap(&st, plugin_id, "plugins.read")?;
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.observe_plugin_hooks(plugin_id);
                }
                Ok(Value::Null)
            }
            ("plugins", "stop-observing-plugins") => {
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.stop_observing_plugin_hooks(plugin_id);
                }
                Ok(Value::Null)
            }

            // ---- extend registrations (free except open-tab/side-panel/navigate/drop) ----
            ("extend", "register-menu") => {
                if let Some(reg) = args.first() {
                    if let Some(menu_id) = reg.get("menuId").and_then(Value::as_str) {
                        st.runtime_contributions.push(PluginContribution {
                            plugin_id: plugin_id.to_owned(),
                            kind: ContributionKind::Menu,
                            id: menu_id.to_owned(),
                            title: None,
                            title_l10n: None,
                            icon: None,
                            accelerator: None,
                            when: reg.get("target").and_then(Value::as_str).map(str::to_owned),
                            metadata: reg.clone(),
                        });
                    }
                }
                Ok(Value::Null)
            }
            ("extend", "register-section") => {
                if let Some(reg) = args.first() {
                    if let Some(pane_id) = reg.get("paneId").and_then(Value::as_str) {
                        let title = reg
                            .pointer("/header/label/val")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        st.runtime_contributions.push(PluginContribution {
                            plugin_id: plugin_id.to_owned(),
                            kind: ContributionKind::ItemPaneSection,
                            id: pane_id.to_owned(),
                            title,
                            title_l10n: None,
                            icon: None,
                            accelerator: None,
                            when: None,
                            metadata: reg.clone(),
                        });
                    }
                }
                Ok(Value::Null)
            }
            ("extend", "register-column") => {
                if let Some(reg) = args.first() {
                    if let Some(data_key) = reg.get("dataKey").and_then(Value::as_str) {
                        let title = reg
                            .pointer("/label/val")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        st.runtime_contributions.push(PluginContribution {
                            plugin_id: plugin_id.to_owned(),
                            kind: ContributionKind::Column,
                            id: data_key.to_owned(),
                            title,
                            title_l10n: None,
                            icon: None,
                            accelerator: None,
                            when: None,
                            metadata: reg.clone(),
                        });
                    }
                }
                Ok(Value::Null)
            }
            ("extend", "register-pref-pane") => {
                if let Some(reg) = args.first() {
                    if let Some(pane_id) = reg.get("paneId").and_then(Value::as_str) {
                        let title = reg
                            .pointer("/label/val")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        st.runtime_contributions.push(PluginContribution {
                            plugin_id: plugin_id.to_owned(),
                            kind: ContributionKind::PreferencePane,
                            id: pane_id.to_owned(),
                            title,
                            title_l10n: None,
                            icon: None,
                            accelerator: None,
                            when: None,
                            metadata: reg.clone(),
                        });
                    }
                }
                Ok(Value::Null)
            }

            // ---- reader registrations & subscriptions ----
            ("reader", "register-listener") => {
                Self::check_cap(&st, plugin_id, "reader.ui")?;
                if let Some(reg) = args.first() {
                    if let Some(id) = reg.get("id").and_then(Value::as_str) {
                        st.runtime_contributions.retain(|c| {
                            !(c.plugin_id == plugin_id
                                && c.kind == ContributionKind::ReaderButton
                                && (c.id == id
                                    || (reader_popup::is_selection_popup_target(reg)
                                        && reader_popup::is_selection_popup_target(&c.metadata))))
                        });
                        st.runtime_contributions.push(PluginContribution {
                            plugin_id: plugin_id.to_owned(),
                            kind: ContributionKind::ReaderButton,
                            id: id.to_owned(),
                            title: None,
                            title_l10n: None,
                            icon: None,
                            accelerator: None,
                            when: Some("reader".to_owned()),
                            metadata: reg.clone(),
                        });
                    }
                }
                Ok(Value::Null)
            }
            ("reader", "subscribe") => {
                Self::check_cap(&st, plugin_id, "reader.read")?;
                let kinds: Vec<String> = args
                    .first()
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(normalize_reader_event_kind)
                            .collect()
                    })
                    .unwrap_or_default();
                // reader-events.on-reader-event uses the typed event bus rather than the
                // older JSON hook dispatcher. Keep both registries in step.
                {
                    let mut bus = st
                        .event_bus
                        .lock()
                        .map_err(|_| ComponentImportError::Trap("event bus poisoned".into()))?;
                    if kinds.is_empty() {
                        // The WIT list replaces the previous list; an empty list subscribes
                        // to no events. Do not turn an unsubscribe into a text subscription.
                        bus.forget_reader_subscription(plugin_id);
                    } else {
                        bus.subscribe_reader(plugin_id, kinds.clone());
                    }
                }
                st.reader_subscriptions.insert(plugin_id.to_owned(), kinds);
                Ok(Value::Null)
            }
            ("reader", "unregister") => {
                if let Some(id) = args.first().and_then(Value::as_str) {
                    st.runtime_contributions
                        .retain(|c| !(c.plugin_id == plugin_id && c.id == id));
                }
                Ok(Value::Null)
            }

            // ---- fs (sandboxed to data / bundled / temp; never escapes root) ----
            ("fs", "read-text") => {
                let path_ref = args
                    .first()
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing path-ref"))?;
                let resolved = resolve_sandboxed_fs_path(&st, plugin_id, path_ref, false)?;
                let text = fs::read_to_string(&resolved)
                    .map_err(|e| ComponentImportError::not_found(format!("{e}")))?;
                Ok(Value::String(text))
            }
            ("fs", "write-text") => {
                let path_ref = args
                    .first()
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing path-ref"))?;
                let text = args.get(1).and_then(Value::as_str).unwrap_or("");
                let resolved = resolve_sandboxed_fs_path(&st, plugin_id, path_ref, true)?;
                if let Some(parent) = resolved.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(&resolved, text.as_bytes())
                    .map_err(|e| ComponentImportError::wit("internal", format!("{e}")))?;
                Ok(path_ref.clone())
            }

            // ---- util (free helpers) ----
            ("util", "uuid-v4") => {
                drop(st);
                let mut bytes = [0u8; 16];
                getrandom::fill(&mut bytes).map_err(|e| {
                    ComponentImportError::Trap(format!("util.uuid-v4 failed: {e}"))
                })?;
                bytes[6] = (bytes[6] & 0x0f) | 0x40;
                bytes[8] = (bytes[8] & 0x3f) | 0x80;
                Ok(Value::String(format!(
                    "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    bytes[0], bytes[1], bytes[2], bytes[3],
                    bytes[4], bytes[5],
                    bytes[6], bytes[7],
                    bytes[8], bytes[9],
                    bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
                )))
            }
            ("util", "random-bytes") => {
                drop(st);
                const MAX_RANDOM_BYTES: u64 = 64 * 1024;
                let count = args
                    .first()
                    .and_then(|v| {
                        v.as_u64().or_else(|| v.get("$big")?.as_str()?.parse().ok())
                    })
                    .unwrap_or(0);
                if count > MAX_RANDOM_BYTES {
                    return Err(ComponentImportError::limit_exceeded(format!(
                        "util.random-bytes is limited to {MAX_RANDOM_BYTES} bytes per call"
                    )));
                }
                let mut buf = vec![0u8; count as usize];
                if !buf.is_empty() {
                    getrandom::fill(&mut buf).map_err(|e| {
                        ComponentImportError::Trap(format!("util.random-bytes failed: {e}"))
                    })?;
                }
                Ok(json!({ "$bytes": base64_encode(&buf) }))
            }
            ("util", "semver-compare") => {
                drop(st);
                let a = args.first().and_then(Value::as_str).unwrap_or("");
                let b = args.get(1).and_then(Value::as_str).unwrap_or("");
                let cmp = match zn_plugin_sup::semver_compare(a, b) {
                    std::cmp::Ordering::Less => -1i32,
                    std::cmp::Ordering::Equal => 0i32,
                    std::cmp::Ordering::Greater => 1i32,
                };
                Ok(json!(cmp))
            }
            ("util", "hash") => {
                drop(st);
                use sha2::Digest as _;
                let alg = args.first().and_then(Value::as_str).unwrap_or("");
                let raw = match args.get(1) {
                    Some(v) if v.get("$bytes").and_then(Value::as_str).is_some() => {
                        let enc = v.get("$bytes").and_then(Value::as_str).unwrap_or("");
                        base64_decode(enc)
                            .map_err(|e| ComponentImportError::invalid_argument(e.to_string()))?
                    }
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .filter_map(|b| b.as_u64().and_then(|n| u8::try_from(n).ok()))
                        .collect(),
                    _ => Vec::new(),
                };
                let digest: Vec<u8> = match alg {
                    "sha256" => sha2::Sha256::digest(&raw).to_vec(),
                    "sha512" => sha2::Sha512::digest(&raw).to_vec(),
                    other => {
                        return Err(ComponentImportError::unavailable(format!(
                            "util.hash algorithm '{other}' is not available in this version of Zinc"
                        )));
                    }
                };
                Ok(json!({ "$bytes": base64_encode(&digest) }))
            }

            // ---- default ----
            _ => Err(ComponentImportError::unavailable(format!(
                "unsupported: no handler for zinc:plugin/{sh}#{fk}"
            ))),
        }
    }
}

/// A running plugin instance. A call that waits for the user ([`PluginHostRuntime::queue_calls`]) holds its
/// lock while the runtime's own lock is free, so code under the runtime's lock only ever takes it with [`idle`].
type SharedComponent = Arc<Mutex<ComponentInstanceHandle>>;

/// The instance when no call is using it. Never waits.
fn idle(component: &SharedComponent) -> Option<MutexGuard<'_, ComponentInstanceHandle>> {
    match component.try_lock() {
        Ok(handle) => Some(handle),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Longest plugin log line that reaches the app's log.
const PLUGIN_LOG_MAX_CHARS: usize = 2_000;

/// `log.write` of a plugin goes to the app's log, named, capped and on one line.
fn forward_plugin_log(plugin_id: &str, level: &str, message: &str) {
    let level = match level {
        "error" => log::Level::Error,
        "warn" | "warning" => log::Level::Warn,
        "debug" => log::Level::Debug,
        "trace" => log::Level::Trace,
        _ => log::Level::Info,
    };
    if !log::log_enabled!(level) {
        return;
    }
    let line: String = message
        .chars()
        .take(PLUGIN_LOG_MAX_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    log::log!(level, "plugin {plugin_id}: {line}");
}

struct LoadedPluginRecord {
    summary: PluginSummary,
    manifest: PluginManifest,
    raw_manifest: Value,
    static_contributions: Vec<PluginContribution>,
    static_mcp_tools: Vec<WitMcpToolDef>,
    web_extractor: Option<WebExtractorManifestConfig>,
    /// The manifest's `document_format` block (a file type the plugin opens in the reader).
    document_format: Option<DocumentFormatManifestConfig>,
    default_prefs: BTreeMap<String, Value>,
    user_prefs: BTreeMap<String, Value>,
    grants: Grants,
    mcp_exposed: bool,
    ui_trees: BTreeMap<String, PluginUiTree>,
    wit_ui_trees: BTreeMap<String, WitUiTree>,
    ui_instances: BTreeMap<String, u64>,
    last_status_note: Option<String>,
    component: Option<SharedComponent>,
    /// The user's on/off choice, which survives a pending permission approval (`state.json`).
    requested_enabled: bool,
}

/// Host runtime managing discovered Zinc WASM plugins, their `zn-plugin-sup` permissions &
/// grants, persistent per-plugin preferences (`prefs/<id>.json`), AOT `.cwasm` cache,
/// in-process Wasmtime 50 Component Model execution, optional `ZhwBridge`, and UI/MCP contributions.
///
/// The underlying Wasmtime [`WasmSandboxEngine`] is initialized lazily on first
/// `.wasm` inspection, precompilation, or execution so startup stays fast and
/// memory-light when no WASM plugin binaries are active.
pub struct PluginHostRuntime {
    sandbox: OnceLock<Result<WasmSandboxEngine, String>>,
    plugins_dir: Option<PathBuf>,
    cache_dir: PathBuf,
    state_file: Option<PathBuf>,
    grants_file: Option<PathBuf>,
    /// `grants.json` contents: what the user allowed and what they were shown, per plugin.
    grant_records: crate::plugin_grants::GrantMap,
    prefs_dir: Option<PathBuf>,
    mcp_exposure_file: Option<PathBuf>,
    plugins: BTreeMap<String, LoadedPluginRecord>,
    runtime_contributions: Vec<PluginContribution>,
    shared_imports: Arc<Mutex<SharedImportState>>,
    next_ui_instance_id: u64,
    /// Reason of the next lifecycle plan of a plugin (`install`, `startup`, ...).
    next_lifecycle_reason: BTreeMap<String, (LifecycleReason, Option<String>)>,
    /// Reason of the next stop of a plugin (`addon-disable` unless set).
    next_stop_reason: BTreeMap<String, LifecycleReason>,
    /// Optional in-process `web-extractor` handlers keyed by plugin id (used alongside live Wasmtime components).
    web_extractor_handlers: BTreeMap<String, Box<dyn WebExtractorHandler>>,
    /// Whether this host keeps the process-wide list of document formats
    /// (`crate::document_format`) up to date. Only the app's own host does.
    publishes_document_formats: bool,
    /// Events for a plugin whose call is waiting for the user, delivered once it returns.
    deferred: Vec<Delivery>,
    /// Failures of such calls, handed to the app with the next queued events.
    deferred_reports: Vec<PluginEventReport>,
}

impl std::fmt::Debug for PluginHostRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHostRuntime")
            .field("cache_dir", &self.cache_dir)
            .field("plugin_count", &self.plugins.len())
            .field("sandbox_initialized", &self.sandbox.get().is_some())
            .finish()
    }
}

impl PluginHostRuntime {
    /// Creates an empty plugin host runtime without touching the filesystem or Wasmtime.
    /// Used during fast first-paint startup before background plugin discovery completes.
    pub fn empty() -> Self {
        let user_dir = user_plugins_dir();
        Self {
            sandbox: OnceLock::new(),
            plugins_dir: user_dir.clone(),
            cache_dir: plugin_cache_dir(),
            state_file: user_dir.as_ref().map(|d| d.join("state.json")),
            grants_file: user_dir.as_ref().map(|d| d.join("grants.json")),
            prefs_dir: user_dir.as_ref().map(|d| d.join("prefs")),
            mcp_exposure_file: user_dir.as_ref().map(|d| d.join("mcp-exposure.json")),
            plugins: BTreeMap::new(),
            runtime_contributions: Vec::new(),
            shared_imports: Arc::new(Mutex::new(SharedImportState::default())),
            next_ui_instance_id: 1,
            next_lifecycle_reason: BTreeMap::new(),
            next_stop_reason: BTreeMap::new(),
            grant_records: Default::default(),
            web_extractor_handlers: BTreeMap::new(),
            publishes_document_formats: false,
            deferred: Vec::new(),
            deferred_reports: Vec::new(),
        }
    }

    /// Discovers plugins from:
    /// 1. `%APPDATA%\zotero-next\plugins` (or `ZN_PLUGINS_DIR` / platform config dir), after copying in,
    ///    once, the packages of the old build's `%APPDATA%\zotero-next-gpui\plugins`,
    /// 2. in debug builds, workspace `plugin-api/samples` for demo/dev visibility.
    pub fn discover() -> Self {
        Self::discover_in(user_plugins_dir(), bun_aot_plugins_dir(), plugin_cache_dir())
    }

    /// [`Self::discover`] with the folders passed in: `current` holds the user's plugins, their state and their
    /// data, `legacy` is the old build's plugin folder (copied into `current` once), `cache_dir` receives compiled
    /// plugins.
    pub fn discover_in(
        current: Option<PathBuf>,
        legacy: Option<PathBuf>,
        cache_dir: PathBuf,
    ) -> Self {
        let mut roots: Vec<(PathBuf, bool)> = Vec::new();
        if let Some(current) = &current {
            if let Some(legacy) = legacy.as_ref().filter(|d| *d != current) {
                import_legacy_plugins(legacy, current);
            }
            roots.push((current.clone(), false));
        }
        // A released app must not list whatever `plugin-api/samples` folder it was started next to.
        if cfg!(debug_assertions) {
            if let Some(samples_dir) = find_samples_plugins_dir() {
                roots.push((samples_dir, true));
            }
        }

        let state_file = current.map(|d| d.join("state.json"));
        Self::discover_with_options(&roots, cache_dir, state_file).unwrap_or_else(|err| {
            log::error!("PluginHostRuntime::discover failed: {err:#}");
            panic!("failed to initialize PluginHostRuntime: {err:#}");
        })
    }

    /// Discovers plugins from explicit `(directory, is_sample)` roots with a custom `.cwasm` cache dir.
    ///
    /// Supports both flat `<root>/<plugin>/manifest.json` and Bun AOT's
    /// `<root>/installed/<id>/manifest.json` package layout.
    /// Only reads lightweight `manifest.json`, `grants.json`, and `prefs/<id>.json` metadata;
    /// Wasmtime Cranelift is not initialized until a `.wasm` binary is actually inspected or invoked.
    pub fn discover_with_options(
        roots: &[(PathBuf, bool)],
        cache_dir: PathBuf,
        state_file: Option<PathBuf>,
    ) -> Result<Self> {
        let base_dir = state_file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let grants_file = base_dir.as_ref().map(|d| d.join("grants.json"));
        let prefs_dir = base_dir.as_ref().map(|d| d.join("prefs"));
        let mcp_exposure_file = base_dir.as_ref().map(|d| d.join("mcp-exposure.json"));

        let saved_enabled = state_file
            .as_deref()
            .and_then(load_enabled_map)
            .unwrap_or_default();
        let saved_grants: crate::plugin_grants::GrantMap = grants_file
            .as_deref()
            .and_then(crate::plugin_grants::load_grants_file)
            .unwrap_or_default();
        let saved_mcp_exposure = mcp_exposure_file
            .as_deref()
            .and_then(load_bool_map)
            .unwrap_or_default();

        let mut plugins = BTreeMap::new();
        for (root, is_sample) in roots {
            if !root.is_dir() {
                continue;
            }
            // Scan both `<root>/installed/*` (Bun AOT layout) and `<root>/*` (flat/samples layout).
            let mut scan_dirs = Vec::new();
            let installed_sub = root.join("installed");
            if installed_sub.is_dir() {
                scan_dirs.push(installed_sub);
            }
            scan_dirs.push(root.clone());

            for dir in scan_dirs {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let plugin_dir = entry.path();
                    if !plugin_dir.is_dir() {
                        continue;
                    }
                    let manifest_path = plugin_dir.join("manifest.json");
                    if !manifest_path.is_file() {
                        continue;
                    }
                    match load_plugin_record(
                        &plugin_dir,
                        &manifest_path,
                        &cache_dir,
                        prefs_dir.as_deref(),
                        *is_sample,
                        &saved_enabled,
                        &saved_grants,
                        &saved_mcp_exposure,
                    ) {
                        Ok(record) => {
                            let id = record.summary.id.clone();
                            // Installed user plugins take precedence over workspace samples with the same ID.
                            if plugins.contains_key(&id) && *is_sample {
                                continue;
                            }
                            plugins.insert(id, record);
                        }
                        Err(err) => {
                            log::warn!(
                                "skipping invalid plugin manifest {}: {err:#}",
                                manifest_path.display()
                            );
                        }
                    }
                }
            }
        }

        let mut shared = SharedImportState {
            data_root: base_dir.as_ref().map(|d| d.join("data")),
            temp_root: base_dir.as_ref().map(|d| d.join("temp")),
            prefs_dir: prefs_dir.clone(),
            secrets_dir: base_dir.as_ref().map(|d| d.join("secrets")),
            ..SharedImportState::default()
        };
        for (id, rec) in &plugins {
            shared.grants.insert(id.clone(), rec.grants.clone());
            shared.manifests.insert(id.clone(), rec.manifest.clone());
            shared
                .default_prefs
                .insert(id.clone(), rec.default_prefs.clone());
            shared.user_prefs.insert(id.clone(), rec.user_prefs.clone());
            shared
                .plugin_dirs
                .insert(id.clone(), rec.summary.plugin_dir.clone());
            shared
                .static_mcp_tools
                .insert(id.clone(), rec.static_mcp_tools.clone());
        }

        let plugins_dir = base_dir
            .clone()
            .or_else(|| {
                roots
                    .iter()
                    .find(|(_, is_sample)| !*is_sample)
                    .map(|(p, _)| p.clone())
            })
            .or_else(user_plugins_dir);

        Ok(Self {
            sandbox: OnceLock::new(),
            plugins_dir,
            cache_dir,
            state_file,
            grants_file,
            grant_records: saved_grants,
            prefs_dir,
            mcp_exposure_file,
            plugins,
            runtime_contributions: Vec::new(),
            shared_imports: Arc::new(Mutex::new(shared)),
            next_ui_instance_id: 1,
            next_lifecycle_reason: BTreeMap::new(),
            next_stop_reason: BTreeMap::new(),
            web_extractor_handlers: BTreeMap::new(),
            publishes_document_formats: false,
            deferred: Vec::new(),
            deferred_reports: Vec::new(),
        })
    }

    fn sandbox_try(&self) -> Result<&WasmSandboxEngine> {
        match self
            .sandbox
            .get_or_init(|| WasmSandboxEngine::new().map_err(|err| format!("{err:#}")))
        {
            Ok(engine) => Ok(engine),
            Err(msg) => bail!("failed to initialize WasmSandboxEngine: {msg}"),
        }
    }

    /// Returns whether the underlying Wasmtime [`WasmSandboxEngine`] has been initialized yet.
    pub fn is_sandbox_initialized(&self) -> bool {
        self.sandbox.get().is_some()
    }

    /// Returns the discovered path to an out-of-process `zhw` binary if bundled alongside the app.
    pub fn zhw_binary_path() -> Option<PathBuf> {
        ZhwBridge::find_binary()
    }

    /// Returns the user plugins directory configured on this runtime, if any.
    pub fn plugins_dir(&self) -> Option<&Path> {
        self.plugins_dir.as_deref()
    }

    /// Returns a reference to the underlying [`WasmSandboxEngine`], lazily initializing
    /// Wasmtime on first access.
    pub fn sandbox(&self) -> &WasmSandboxEngine {
        self.sandbox_try().unwrap_or_else(|err| {
            log::error!("PluginHostRuntime::sandbox failed to initialize Wasmtime: {err:#}");
            panic!("{err:#}");
        })
    }

    /// Attaches a live [`PluginHostContext`] (DB path, `CiteRuntime`, attachments dir, secrets dir)
    /// so in-process WASM component host imports execute against live Zinc services.
    pub fn set_host_context(&mut self, mut ctx: PluginHostContext) {
        if let Ok(mut st) = self.shared_imports.lock() {
            if ctx.secrets_dir.is_none() {
                ctx.secrets_dir = st.secrets_dir.clone();
            }
            st.host_context = Some(ctx);
        }
    }

    /// Returns a clone of the attached [`PluginHostContext`], if configured.
    pub fn host_context(&self) -> Option<PluginHostContext> {
        self.shared_imports
            .lock()
            .ok()
            .and_then(|st| st.host_context.clone())
    }
    /// Returns the shared host for plugin UI imports and GPUI action delivery.
    pub fn plugin_ui_host(&self) -> PluginUiHost {
        self.shared_imports
            .lock()
            .map(|st| st.ui_host.clone())
            .unwrap_or_default()
    }

    /// Returns the shared registry for `extend` imports and UI reads.
    pub fn extend_registry(&self) -> SharedExtendRegistry {
        self.shared_imports
            .lock()
            .map(|st| st.extend_registry.clone())
            .unwrap_or_default()
    }

    /// Keeps the prompts of the plugins this host runs in `prompts`, which a window already reads.
    pub fn set_chat_prompts(&self, prompts: ChatPrompts) {
        if let Ok(mut st) = self.shared_imports.lock() {
            st.chat_prompts = prompts;
        }
    }

    /// The ready-made prompts plugins offer in AI Chat, for the UI to read.
    pub fn chat_prompts(&self) -> ChatPrompts {
        self.shared_imports
            .lock()
            .map(|st| st.chat_prompts.clone())
            .unwrap_or_default()
    }

    /// Returns the shared host for `reader` state reads and control actions.
    pub fn plugin_reader_host(&self) -> PluginReaderHost {
        self.shared_imports
            .lock()
            .map(|st| st.reader_host.clone())
            .unwrap_or_default()
    }

    /// Shares the live reader state with the replacement runtime during deferred startup.
    pub fn set_plugin_reader_host(&mut self, host: PluginReaderHost) {
        self.shared_imports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reader_host = host;
    }

    /// Installs (or removes, with `None`) the trusted host-side bridge for
    /// `zinc:plugin/research@0.1.0`. Even when installed, plugins are denied
    /// unless explicitly authorized with [`Self::authorize_research_plugin`].
    pub fn set_research_workflow_bridge(&mut self, bridge: Option<Arc<dyn ResearchWorkflowBridge>>) {
        if let Ok(st) = self.shared_imports.lock() {
            st.research_host.set_bridge(bridge);
        }
    }

    /// Returns a clone of the installed [`ResearchWorkflowBridge`], if any.
    pub fn research_workflow_bridge(&self) -> Option<Arc<dyn ResearchWorkflowBridge>> {
        self.shared_imports
            .lock()
            .ok()
            .and_then(|st| st.research_host.bridge())
    }

    /// Explicitly authorizes `plugin_id` to invoke the host research workflow bridge.
    /// Deny-by-default: arbitrary plugins cannot launch agents or invoke research workflows.
    pub fn authorize_research_plugin(&mut self, plugin_id: &str) {
        if let Ok(st) = self.shared_imports.lock() {
            st.research_host.authorize_plugin(plugin_id);
        }
    }

    /// Revokes research workflow bridge authorization for `plugin_id`.
    pub fn revoke_research_plugin(&mut self, plugin_id: &str) -> bool {
        self.shared_imports
            .lock()
            .map(|st| st.research_host.revoke_plugin(plugin_id))
            .unwrap_or(false)
    }

    /// Returns `true` if `plugin_id` is currently authorized to call the research workflow bridge.
    pub fn is_research_plugin_authorized(&self, plugin_id: &str) -> bool {
        self.shared_imports
            .lock()
            .map(|st| st.research_host.is_authorized(plugin_id))
            .unwrap_or(false)
    }

    /// Lists plugin ids currently authorized to call the research workflow bridge.
    pub fn authorized_research_plugins(&self) -> Vec<String> {
        self.shared_imports
            .lock()
            .map(|st| st.research_host.authorized_plugins())
            .unwrap_or_default()
    }

    /// Directly invokes an in-process `zinc:plugin@0.1.0` host-import handler (using the exact same
    /// [`ComponentImportDispatcher`] path as live Wasmtime components) for `plugin_id`.
    pub fn call_host_import(
        &self,
        plugin_id: &str,
        iface: &str,
        func: &str,
        args: &[Value],
    ) -> std::result::Result<Value, ComponentImportError> {
        let dispatcher = InProcessHostDispatcher {
            state: self.shared_imports.clone(),
        };
        dispatcher.call_import(plugin_id, iface, func, args)
    }

    /// Installs (or removes, with `None`) a hook that may answer plugin imports before the built-in handlers run: the way a test
    /// harness stubs `extend`, `timers`, `library`, ... with its own values. See [`ImportInterceptor`].
    pub fn set_import_interceptor(&self, interceptor: Option<ImportInterceptor>) {
        if let Ok(mut st) = self.shared_imports.lock() {
            st.import_interceptor = interceptor;
        }
    }

    /// Starts (`true`, with an empty list) or stops (`false`) recording every import call the plugins make.
    pub fn set_import_trace(&self, on: bool) {
        if let Ok(mut st) = self.shared_imports.lock() {
            st.import_trace = on.then(Vec::new);
        }
    }

    /// The import calls recorded since the last call (or since tracing started); empty while tracing is off.
    pub fn take_import_trace(&self) -> Vec<ImportTraceEntry> {
        match self.shared_imports.lock() {
            Ok(mut st) => st
                .import_trace
                .as_mut()
                .map(std::mem::take)
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// Starts every enabled plugin that has a compiled `.wasm` Component binary on disk and is not
    /// already running. Non-fatal on per-plugin errors (logged via `log::warn!`), and does NOT
    /// initialize Wasmtime if no enabled plugin has a `.wasm` binary on disk.
    pub fn start_enabled_plugins(&mut self) -> Vec<(String, Result<WireResult>)> {
        let candidates: Vec<String> = self
            .plugins
            .iter()
            .filter(|(_, rec)| {
                rec.summary.enabled
                    && rec.component.is_none()
                    && !is_document_format_only(rec)
                    && (rec.summary.world == "language-pack"
                        || rec.summary.wasm_path.as_ref().is_some_and(|p| p.is_file()))
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut outcomes = Vec::with_capacity(candidates.len());
        for id in candidates {
            let res = self.start_plugin(&id);
            if let Err(ref err) = res {
                log::warn!("failed to start enabled plugin '{id}': {err:#}");
            }
            outcomes.push((id, res));
        }
        outcomes
    }

    /// Lists all discovered plugins sorted by ID.
    pub fn list_plugins(&self) -> Vec<PluginSummary> {
        self.plugins.values().map(|r| r.summary.clone()).collect()
    }

    /// Looks up a discovered plugin summary by ID.
    pub fn get_plugin(&self, id: &str) -> Option<PluginSummary> {
        self.plugins.get(id).map(|r| r.summary.clone())
    }

    /// Returns the parsed `zn_plugin_sup::PluginManifest` for a plugin ID.
    pub fn manifest(&self, id: &str) -> Option<&PluginManifest> {
        self.plugins.get(id).map(|r| &r.manifest)
    }

    /// Enables or disables a plugin by ID, persisting the state if a state file is configured.
    /// Disabling unloads any live component instance and clears its runtime registrations.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<bool> {
        if enabled {
            if let Some(rec) = self.plugins.get(id) {
                if !rec.summary.pending_approval.is_empty() {
                    // The old `setEnabled`: a plugin whose update adds permissions cannot be
                    // switched on before those permissions are approved.
                    bail!("'{id}' needs its new permissions approved before it can be turned on");
                }
            }
        }
        if !enabled {
            let _ = self.stop_plugin(id);
        }
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        rec.summary.enabled = enabled;
        rec.requested_enabled = enabled;
        if enabled {
            // Enabling an installed plugin runs `startup` with `addon-enable`, not `app-startup`.
            self.set_next_lifecycle_reason(id, LifecycleReason::AddonEnable, None);
            self.with_event_bus(|bus| bus.clear_failure(id));
        }
        self.persist_enabled_state();
        Ok(enabled)
    }

    /// Installs (or upgrades) a package with no prompt shown: only the low-risk required ids of a
    /// fresh install are granted, and an update that adds permissions stays off until the user
    /// approves them (see `plugin_install::PluginHostRuntime::plan_plugin_install` and
    /// `install_plugin_with_approval`).
    pub fn install_plugin_from_path(&mut self, source: &Path) -> Result<PluginSummary> {
        self.install_plugin_with_approval(source, None)
    }

    /// Uninstalls a plugin by ID and removes its data unless the caller requests otherwise.
    pub fn uninstall_plugin(&mut self, id: &str) -> Result<String> {
        self.uninstall_plugin_keeping_data(id, false)
    }

    // =========================================================================
    // Permissions & `zn-plugin-sup` Capability Enforcement
    // =========================================================================

    /// Returns the live granted [`Grants`] (`capabilities` + `net_hosts`) for a plugin.
    pub fn grants(&self, id: &str) -> Option<Grants> {
        self.plugins.get(id).map(|r| r.grants.clone())
    }

    /// Replaces the live [`Grants`] for a plugin and persists `grants.json`.
    pub fn set_grants(&mut self, id: &str, grants: Grants) -> Result<()> {
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        rec.grants = grants.clone();
        if let Ok(mut st) = self.shared_imports.lock() {
            if !evaluate_permission_check(&flatten_grants(&grants), "reader.read") {
                st.reader_subscriptions.remove(id);
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.forget_reader_subscription(id);
                }
            }
            st.grants.insert(id.to_owned(), grants);
        }
        self.sync_grant_record(id);
        self.persist_grants();
        Ok(())
    }

    /// Grants a single capability ID (e.g. `"library.read"`) or network host entry
    /// (e.g. `"net.hosts:api.crossref.org"`) to a plugin. Rejects unknown capabilities fail-closed.
    pub fn grant_permission(&mut self, id: &str, perm_id: &str) -> Result<()> {
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        if let Some(host_entry) = perm_id.strip_prefix(zn_plugin_sup::NET_PREFIX) {
            zn_plugin_sup::parse_host_entry(host_entry)
                .map_err(|e| anyhow::anyhow!("invalid net host permission '{perm_id}': {e}"))?;
            if !rec.grants.net_hosts.iter().any(|h| h == host_entry) {
                rec.grants.net_hosts.push(host_entry.to_owned());
            }
        } else {
            if !is_supported_host_capability(perm_id) {
                bail!("unknown zinc:plugin@0.1.0 capability id: '{perm_id}'");
            }
            if !rec.grants.capabilities.iter().any(|c| c == perm_id) {
                rec.grants.capabilities.push(perm_id.to_owned());
            }
        }
        let updated = rec.grants.clone();
        if let Ok(mut st) = self.shared_imports.lock() {
            st.grants.insert(id.to_owned(), updated);
        }
        self.sync_grant_record(id);
        self.persist_grants();
        Ok(())
    }

    /// Revokes a previously granted capability ID or `"net.hosts:<entry>"` from a plugin.
    pub fn revoke_permission(&mut self, id: &str, perm_id: &str) -> Result<()> {
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        if let Some(host_entry) = perm_id.strip_prefix(zn_plugin_sup::NET_PREFIX) {
            rec.grants.net_hosts.retain(|h| h != host_entry);
        } else {
            rec.grants.capabilities.retain(|c| c != perm_id);
        }
        let updated = rec.grants.clone();
        if let Ok(mut st) = self.shared_imports.lock() {
            if !evaluate_permission_check(&flatten_grants(&updated), "reader.read") {
                st.reader_subscriptions.remove(id);
                if let Ok(mut bus) = st.event_bus.lock() {
                    bus.forget_reader_subscription(id);
                }
            }
            st.grants.insert(id.to_owned(), updated);
        }
        self.sync_grant_record(id);
        self.persist_grants();
        Ok(())
    }

    /// Evaluates `permissions.check` (`granted | denied | optional | undeclared`) via `zn-plugin-sup`.
    pub fn check_permission(&self, id: &str, perm_id: &str) -> PermissionState {
        let Some(rec) = self.plugins.get(id) else {
            return PermissionState::Undeclared;
        };
        permission_state(&rec.manifest, &rec.grants, perm_id)
    }

    /// Enforces a capability check fail-closed using `zn_plugin_sup::evaluate_permission_check`
    /// (plus extended host-bridge capabilities).
    pub fn require_permission(&self, id: &str, perm_id: &str) -> Result<(), String> {
        let rec = self
            .plugins
            .get(id)
            .ok_or_else(|| format!("unknown plugin id: {id}"))?;
        let flat = flatten_grants(&rec.grants);
        let ok = if is_known_capability(perm_id) {
            evaluate_permission_check(&flat, perm_id)
        } else if is_supported_host_capability(perm_id) {
            rec.grants.capabilities.iter().any(|c| c == perm_id)
        } else {
            false
        };
        if ok {
            Ok(())
        } else {
            Err(format!("permission-denied({perm_id})"))
        }
    }

    /// Enforces `permissions.net.hosts` against `url` (including private/loopback rules and
    /// mandatory refusal of Zotero/Zinc local ports 23119 & 23120).
    pub fn check_net_host(&self, id: &str, url: &str) -> Result<NetHostMatch, String> {
        let rec = self
            .plugins
            .get(id)
            .ok_or_else(|| format!("unknown plugin id: {id}"))?;
        enforce_net_host_rules(&rec.grants.net_hosts, url)
    }

    /// Lists every declared permission of a plugin paired with its live [`PermissionState`].
    pub fn list_permission_states(&self, id: &str) -> Vec<(String, PermissionState)> {
        let Some(rec) = self.plugins.get(id) else {
            return Vec::new();
        };
        list_permissions(&rec.manifest, &rec.grants)
    }

    /// Computes an install/upgrade permission diff against `next_manifest` via `zn-plugin-sup`.
    pub fn diff_upgrade_permissions(
        &self,
        id: &str,
        next_manifest: &PluginManifest,
    ) -> Result<ApprovalDiff> {
        let rec = self
            .plugins
            .get(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        Ok(diff_install_permissions(Some(&rec.manifest), next_manifest))
    }

    // =========================================================================
    // Per-Plugin Persistent Preferences (`prefs/<id>.json`, `lifecycle.wit`)
    // =========================================================================

    /// Returns the effective preference value (user-set override, else manifest `default_prefs`).
    pub fn get_pref(&self, id: &str, key: &str) -> Option<Value> {
        let rec = self.plugins.get(id)?;
        rec.user_prefs
            .get(key)
            .or_else(|| rec.default_prefs.get(key))
            .cloned()
    }

    /// Returns `true` if `key` has an explicit user-set value (distinct from manifest default).
    pub fn has_user_pref(&self, id: &str, key: &str) -> bool {
        self.plugins
            .get(id)
            .is_some_and(|r| r.user_prefs.contains_key(key))
    }

    /// Lists all effective preferences of a plugin, optionally filtered by `prefix`.
    pub fn get_all_prefs(&self, id: &str, prefix: Option<&str>) -> Vec<PluginPrefEntry> {
        let Some(rec) = self.plugins.get(id) else {
            return Vec::new();
        };
        collect_pref_entries(Some(&rec.default_prefs), Some(&rec.user_prefs), prefix)
    }

    /// Sets one plugin preference, enforcing `lifecycle.wit` validation & persisting `prefs/<id>.json`.
    pub fn set_pref(&mut self, id: &str, key: &str, value: Value) -> Result<(), String> {
        self.set_many_prefs(id, &[(key.to_owned(), value)])
    }

    /// Atomically validates and writes multiple preferences (all-or-none, matching `prefs.set-many`).
    pub fn set_many_prefs(&mut self, id: &str, entries: &[(String, Value)]) -> Result<(), String> {
        let rec = self
            .plugins
            .get_mut(id)
            .ok_or_else(|| format!("unknown plugin id: {id}"))?;
        let mut staged = rec.user_prefs.clone();
        for (k, v) in entries {
            validate_pref_write(k, v, &rec.default_prefs, &staged)
                .map_err(|(tag, msg)| format!("{tag}: {msg}"))?;
            staged.insert(k.clone(), v.clone());
        }
        rec.user_prefs = staged.clone();
        if let Ok(mut st) = self.shared_imports.lock() {
            st.user_prefs.insert(id.to_owned(), staged.clone());
        }
        if let Some(dir) = self.prefs_dir.as_deref() {
            persist_plugin_prefs_file(dir, id, &staged)
                .map_err(|e| format!("failed to persist plugin prefs: {e:#}"))?;
        }
        Ok(())
    }

    /// Clears a user-set preference so the manifest default takes effect again (`prefs.clear`).
    pub fn clear_pref(&mut self, id: &str, key: &str) -> Result<(), String> {
        let rec = self
            .plugins
            .get_mut(id)
            .ok_or_else(|| format!("unknown plugin id: {id}"))?;
        rec.user_prefs.remove(key);
        let snapshot = rec.user_prefs.clone();
        if let Ok(mut st) = self.shared_imports.lock() {
            st.user_prefs.insert(id.to_owned(), snapshot.clone());
        }
        if let Some(dir) = self.prefs_dir.as_deref() {
            persist_plugin_prefs_file(dir, id, &snapshot)
                .map_err(|e| format!("failed to persist plugin prefs: {e:#}"))?;
        }
        Ok(())
    }

    /// Clears all user-set preferences under `prefix` (or all if `None`) except keys in `except`.
    pub fn reset_prefs(
        &mut self,
        id: &str,
        prefix: Option<&str>,
        except: &[String],
    ) -> Result<(), String> {
        let rec = self
            .plugins
            .get_mut(id)
            .ok_or_else(|| format!("unknown plugin id: {id}"))?;
        let except_set: HashSet<&str> = except.iter().map(String::as_str).collect();
        rec.user_prefs.retain(|k, _| {
            let matches_prefix = prefix.is_none_or(|p| k.starts_with(p));
            !matches_prefix || except_set.contains(k.as_str())
        });
        let snapshot = rec.user_prefs.clone();
        if let Ok(mut st) = self.shared_imports.lock() {
            st.user_prefs.insert(id.to_owned(), snapshot.clone());
        }
        if let Some(dir) = self.prefs_dir.as_deref() {
            persist_plugin_prefs_file(dir, id, &snapshot)
                .map_err(|e| format!("failed to persist plugin prefs: {e:#}"))?;
        }
        Ok(())
    }

    // =========================================================================
    // AOT Precompilation, Component Lifecycle & Dynamic Export Invocation
    // =========================================================================

    /// AOT-precompiles a plugin's `.wasm` binary to a host-managed `.cwasm` cache file.
    pub fn precompile_plugin(&mut self, id: &str) -> Result<PathBuf> {
        let wasm_path = {
            let rec = self
                .plugins
                .get(id)
                .with_context(|| format!("unknown plugin id: {id}"))?;
            rec.summary
                .wasm_path
                .clone()
                .with_context(|| format!("plugin '{id}' has no compiled .wasm file on disk"))?
        };
        if !wasm_path.is_file() {
            bail!(
                "plugin '{id}' wasm binary does not exist at {}",
                wasm_path.display()
            );
        }

        let wasm_bytes = fs::read(&wasm_path)
            .with_context(|| format!("failed to read {}", wasm_path.display()))?;
        let cwasm_path = cwasm_path_for(&self.cache_dir, id);
        let artifact = self
            .sandbox_try()?
            .precompile_and_cache(&wasm_bytes, &cwasm_path)?;

        if let Some(rec) = self.plugins.get_mut(id) {
            rec.summary.aot_cached = true;
            rec.summary.cwasm_path = Some(artifact.cache_path.clone());
        }
        Ok(artifact.cache_path)
    }

    /// Instantiates a plugin's `zinc:plugin@0.1.0` WebAssembly Component in-process (reusing
    /// its `.cwasm` AOT cache when fresh) and invokes `lifecycle.startup(data, "app-startup")`.
    pub fn start_plugin(&mut self, id: &str) -> Result<WireResult> {
        self.start_plugin_lifecycle(id)
    }

    /// Stops a running plugin component (`lifecycle.shutdown`), drops its instance, and clears
    /// all runtime contributions/MCP tools registered by that plugin.
    pub fn stop_plugin(&mut self, id: &str) -> Result<()> {
        self.stop_plugin_lifecycle(id)
    }

    /// Invokes any exported `zinc:plugin@0.1.0` component function dynamically (e.g.
    /// `("ui-events", "mount")`, `("extend-handlers", "on-column-values")`, `("mcp-handler", "on-mcp-call")`).
    pub fn call_component_export(
        &mut self,
        id: &str,
        iface: &str,
        func: &str,
        args: &[Value],
    ) -> Result<WireResult> {
        let engine = self
            .is_sandbox_initialized()
            .then(|| self.sandbox_try().map(|s| s.engine().clone()).ok())
            .flatten();
        let rec = self
            .plugins
            .get(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        let Some(component) = rec.component.as_ref() else {
            return Ok(WireResult::Err(WireError::NotLoaded {
                plugin: id.to_owned(),
            }));
        };
        let Some(mut handle) = idle(component) else {
            return Ok(WireResult::Err(WireError::Internal {
                message: format!("plugin '{id}' is waiting for the user"),
            }));
        };
        let res = match engine {
            // One call may not hold the UI thread forever.
            Some(engine) => {
                handle.call_export_within(iface, func, args, &engine, EVENT_CALL_DEADLINE_MS)
            }
            None => handle.call_export(iface, func, args),
        };
        drop(handle);
        self.sync_shared_runtime_contributions();
        Ok(res)
    }

    /// Registers an additional runtime contribution (menu, column, item-pane section, reader button).
    pub fn register_contribution(&mut self, contribution: PluginContribution) {
        self.runtime_contributions.push(contribution);
    }

    /// Lists all contributions from enabled plugins and shared `extend` registrations.
    pub fn contributions(&self) -> Vec<PluginContribution> {
        let mut out = Vec::new();
        for rec in self.plugins.values() {
            if rec.summary.enabled {
                out.extend(rec.static_contributions.iter().cloned());
            }
        }
        for c in &self.runtime_contributions {
            let enabled = self
                .plugins
                .get(&c.plugin_id)
                .is_none_or(|r| r.summary.enabled);
            if enabled {
                out.push(c.clone());
            }
        }
        if let Ok(st) = self.shared_imports.lock() {
            for c in &st.runtime_contributions {
                let enabled = self
                    .plugins
                    .get(&c.plugin_id)
                    .is_none_or(|r| r.summary.enabled);
                if enabled {
                    out.push(c.clone());
                }
            }
        }
        out.extend(crate::host_extend::plugin_contributions(
            &self.extend_registry().lock(),
        ));
        out
    }

    /// Inspects a plugin's `.wasm` binary using Wasmtime 50.0.2, returning its kind
    /// (component vs core module), size, imports, exports, and AOT cache status.
    pub fn inspect_wasm(&self, id: &str) -> Result<WasmInspection> {
        let rec = self
            .plugins
            .get(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        let wasm_path = rec
            .summary
            .wasm_path
            .clone()
            .with_context(|| format!("plugin '{id}' has no .wasm binary on disk"))?;
        if !wasm_path.is_file() {
            bail!(
                "plugin '{id}' wasm binary does not exist at {}",
                wasm_path.display()
            );
        }

        let bytes = fs::read(&wasm_path)
            .with_context(|| format!("failed to read {}", wasm_path.display()))?;
        let size_bytes = bytes.len() as u64;
        let kind = WasmSandboxEngine::detect_wasm_kind(&bytes)?;
        let engine = self.sandbox_try()?.engine();

        let (imports, exports) = match kind {
            WasmArtifactKind::Component => {
                let comp = Component::new(engine, &bytes).map_err(|e| {
                    anyhow::anyhow!("failed to inspect component {}: {e:#}", wasm_path.display())
                })?;
                let ct = comp.component_type();
                let mut imports = Vec::new();
                for (name, ext) in ct.imports(engine) {
                    if let ComponentItem::ComponentInstance(ci) = ext.ty {
                        for (fn_name, _) in ci.exports(engine) {
                            imports.push(format!("{name}#{fn_name}"));
                        }
                    } else {
                        imports.push(name.to_owned());
                    }
                }
                let mut exports = Vec::new();
                for (name, ext) in ct.exports(engine) {
                    if let ComponentItem::ComponentInstance(ci) = ext.ty {
                        for (fn_name, _) in ci.exports(engine) {
                            exports.push(format!("{name}#{fn_name}"));
                        }
                    } else {
                        exports.push(name.to_owned());
                    }
                }
                (imports, exports)
            }
            WasmArtifactKind::Module => {
                let module = Module::new(engine, &bytes).map_err(|e| {
                    anyhow::anyhow!("failed to inspect module {}: {e:#}", wasm_path.display())
                })?;
                let imports = module
                    .imports()
                    .map(|imp| format!("{}::{}", imp.module(), imp.name()))
                    .collect();
                let exports = module.exports().map(|exp| exp.name().to_owned()).collect();
                (imports, exports)
            }
        };

        Ok(WasmInspection {
            plugin_id: id.to_owned(),
            wasm_path,
            size_bytes,
            kind,
            imports,
            exports,
            aot_cached: rec.summary.aot_cached,
        })
    }

    // =========================================================================
    // Declarative UI Tree Rendering & Interactive Actions (`ui.wit`)
    // =========================================================================

    /// Returns the last canonical [`WitUiTree`] (`ui-tree.schema.json`) rendered for `(plugin_id, surface)`.
    pub fn wit_ui_tree(&self, plugin_id: &str, surface: &str) -> Option<&WitUiTree> {
        self.plugins
            .get(plugin_id)
            .and_then(|r| r.wit_ui_trees.get(surface))
    }

    /// Renders (or retrieves) a plugin's declarative [`PluginUiTree`] for the given `surface`
    /// (e.g. `"item-pane-section"`, `"preferences-pane"`, `"card"`).
    ///
    /// Dispatch priority:
    /// 1. Live `zinc:plugin@0.1.0` Component export `ui-events.mount` / `ui-events.update-context`
    ///    (validating `ui-tree.schema.json` + applying `WitPatchSet` / `resync` if needed).
    /// 2. Legacy core-module linear-memory JSON export (`render_ui_json` / `ui_render`).
    /// 3. Manifest-declared `ui` schema or structured preference/card panel fallback.
    pub fn render_ui_tree(
        &mut self,
        plugin_id: &str,
        surface: &str,
        context: Option<Value>,
    ) -> Result<PluginUiTree, String> {
        let surface_key = if surface.trim().is_empty() {
            "preferences-pane"
        } else {
            surface.trim()
        };

        // 1. Try live `zinc:plugin@0.1.0` component `ui-events.mount` / `update-context`.
        if let Some(tree) = self.try_render_component_ui(plugin_id, surface_key, context.as_ref()) {
            return Ok(tree);
        }

        let (wasm_candidate, prefs_snapshot) = {
            let rec = self
                .plugins
                .get(plugin_id)
                .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;
            (rec.summary.wasm_path.clone(), rec.effective_prefs())
        };

        // 2. Try core-module JSON export (`render_ui_json` / `ui_render`).
        if let Some(wasm_path) = wasm_candidate {
            let input = json!({
                "pluginId": plugin_id,
                "surface": surface_key,
                "prefs": prefs_snapshot,
                "context": context.unwrap_or(Value::Null),
            })
            .to_string();
            let cwasm_path = cwasm_path_for(&self.cache_dir, plugin_id);
            if let Some(output_json) = self.try_exec_wasm_json_export(
                &wasm_path,
                &cwasm_path,
                &["render_ui_json", "ui_render"],
                &input,
            ) {
                if let Some(tree) = parse_wasm_ui_tree_output(&output_json, plugin_id, surface_key)
                {
                    if let Some(rec) = self.plugins.get_mut(plugin_id) {
                        let wit = WitUiTree {
                            rev: 0,
                            styles: Vec::new(),
                            root: tree.root.to_wit_schema_node(),
                        };
                        rec.wit_ui_trees.insert(surface_key.to_owned(), wit);
                        rec.ui_trees.insert(surface_key.to_owned(), tree.clone());
                    }
                    return Ok(tree);
                }
            }
        }

        // 3. Manifest-declared UI or structured interactive fallback tree.
        let rec = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;
        let effective = rec.effective_prefs();
        let tree = build_manifest_fallback_tree(
            &rec.summary.id,
            &rec.summary.name,
            &rec.summary.version,
            &rec.summary.world,
            rec.summary.description.as_deref(),
            rec.summary.author.as_deref(),
            &rec.summary.declared_permissions.capabilities,
            surface_key,
            &effective,
            &rec.raw_manifest,
            rec.last_status_note.as_deref(),
        );
        let wit = WitUiTree {
            rev: 0,
            styles: Vec::new(),
            root: tree.root.to_wit_schema_node(),
        };
        rec.wit_ui_trees.insert(surface_key.to_owned(), wit);
        rec.ui_trees.insert(surface_key.to_owned(), tree.clone());
        Ok(tree)
    }

    /// Dispatches an interactive [`PluginUiAction`] to the target plugin, executing its component
    /// `ui-events.on-event` export when loaded, core-module `handle_ui_action` when available,
    /// or updating and persisting its manifest-driven preferences and UI tree otherwise.
    pub fn invoke_ui_action(&mut self, action: PluginUiAction) -> Result<PluginUiTree, String> {
        let plugin_id = action.plugin_id.clone();
        let surface = action
            .payload
            .get("surface")
            .and_then(Value::as_str)
            .unwrap_or("preferences-pane")
            .to_owned();

        // Never fall back to the manifest tree (which writes prefs) for a plugin that is only busy.
        let busy = self
            .plugins
            .get(&plugin_id)
            .and_then(|r| r.component.as_ref())
            .is_some_and(|c| idle(c).is_none());
        if busy {
            return Err("this plugin is still waiting for your answer".to_owned());
        }

        // 1. Live `zinc:plugin@0.1.0` component `ui-events.on-event`.
        if let Some(tree) = self.try_dispatch_component_ui_event(&action, &surface) {
            return Ok(tree);
        }

        let wasm_candidate = {
            let rec = self
                .plugins
                .get(&plugin_id)
                .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;
            rec.summary.wasm_path.clone()
        };

        // 2. Core-module JSON export.
        if let Some(wasm_path) = wasm_candidate {
            let input = serde_json::to_string(&action).unwrap_or_else(|_| "{}".to_owned());
            let cwasm_path = cwasm_path_for(&self.cache_dir, &plugin_id);
            if let Some(output_json) = self.try_exec_wasm_json_export(
                &wasm_path,
                &cwasm_path,
                &["handle_ui_action", "on_ui_action"],
                &input,
            ) {
                if let Some(tree) = parse_wasm_ui_tree_output(&output_json, &plugin_id, &surface) {
                    if let Some(rec) = self.plugins.get_mut(&plugin_id) {
                        rec.ui_trees.insert(surface, tree.clone());
                    }
                    return Ok(tree);
                }
            }
        }

        // 3. Manifest-backed interactive state update (with persistent `prefs/<id>.json` writes).
        if !self.plugins.contains_key(&plugin_id) {
            return Err(format!("unknown plugin id: {plugin_id}"));
        }

        if action.control_id == "reset_prefs" {
            self.reset_prefs(&plugin_id, None, &[])?;
            if let Some(rec) = self.plugins.get_mut(&plugin_id) {
                rec.last_status_note = Some("Restored default plugin settings.".to_owned());
            }
        } else if action.control_id == "refresh" {
            if let Some(rec) = self.plugins.get_mut(&plugin_id) {
                rec.last_status_note = Some("Refreshed plugin UI state.".to_owned());
            }
        } else if let Some(pref_key) = action.control_id.strip_prefix("pref:") {
            let current = self.get_pref(&plugin_id, pref_key);
            let next_val = extract_control_value(&action.payload, current.as_ref());
            self.set_pref(&plugin_id, pref_key, next_val)?;
            if let Some(rec) = self.plugins.get_mut(&plugin_id) {
                rec.last_status_note = Some(format!("Updated preference '{pref_key}'."));
            }
        } else {
            if let Some(existing) = self.get_pref(&plugin_id, &action.control_id) {
                let next_val = extract_control_value(&action.payload, Some(&existing));
                let _ = self.set_pref(&plugin_id, &action.control_id, next_val);
            }
            if let Some(rec) = self.plugins.get_mut(&plugin_id) {
                rec.last_status_note = Some(format!("Handled action '{}'.", action.control_id));
            }
        }

        let rec = self
            .plugins
            .get_mut(&plugin_id)
            .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;
        let effective = rec.effective_prefs();
        let mut tree = build_manifest_fallback_tree(
            &rec.summary.id,
            &rec.summary.name,
            &rec.summary.version,
            &rec.summary.world,
            rec.summary.description.as_deref(),
            rec.summary.author.as_deref(),
            &rec.summary.declared_permissions.capabilities,
            &surface,
            &effective,
            &rec.raw_manifest,
            rec.last_status_note.as_deref(),
        );
        let _ = tree
            .root
            .apply_control_update(&action.control_id, &action.payload);
        let wit = WitUiTree {
            rev: rec
                .wit_ui_trees
                .get(&surface)
                .map_or(1, |t| t.rev.saturating_add(1)),
            styles: Vec::new(),
            root: tree.root.to_wit_schema_node(),
        };
        rec.wit_ui_trees.insert(surface.clone(), wit);
        rec.ui_trees.insert(surface, tree.clone());
        Ok(tree)
    }

    fn try_render_component_ui(
        &mut self,
        plugin_id: &str,
        surface: &str,
        context: Option<&Value>,
    ) -> Option<PluginUiTree> {
        let engine = self
            .sandbox
            .get()
            .and_then(|s| s.as_ref().ok())
            .map(|s| s.engine().clone());
        let component = self.plugins.get(plugin_id)?.component.clone()?;
        let Some(mut handle) = idle(&component) else {
            // It is waiting for the user: keep what is shown.
            return self.plugins.get(plugin_id)?.ui_trees.get(surface).cloned();
        };
        if !handle.has_export("ui-events", "mount") {
            return None;
        }
        let instance_id = {
            let rec = self.plugins.get_mut(plugin_id)?;
            if let Some(&existing) = rec.ui_instances.get(surface) {
                (existing, false)
            } else {
                let id = self.next_ui_instance_id;
                self.next_ui_instance_id = self.next_ui_instance_id.saturating_add(1);
                rec.ui_instances.insert(surface.to_owned(), id);
                (id, true)
            }
        };
        let fn_name = if instance_id.1 {
            "mount"
        } else {
            "update-context"
        };
        let params_str = context
            .map(|v| v.to_string())
            .unwrap_or_else(|| "{}".to_owned());
        let ctx_val = json!({
            "view": surface,
            "surface": surface,
            "params": params_str,
            "theme": "light",
            "width": Value::Null,
            "height": Value::Null,
            "locale": "en-US",
        });
        let args = [json!({ "$big": instance_id.0.to_string() }), ctx_val];
        let res = match &engine {
            Some(eng) => handle.call_export_within("ui-events", fn_name, &args, eng, UI_CALL_DEADLINE_MS),
            None => handle.call_export("ui-events", fn_name, &args),
        };
        drop(handle);
        if let Some(failure) = component_call_failure(&format!("ui-events.{fn_name}"), &res) {
            let report = self.record_plugin_failure(plugin_id, &failure);
            self.defer_failures([report]);
            return None;
        }
        let rec = self.plugins.get_mut(plugin_id)?;
        apply_component_render_result(rec, surface, instance_id.0, res, engine.as_ref())
    }

    fn try_dispatch_component_ui_event(
        &mut self,
        action: &PluginUiAction,
        surface: &str,
    ) -> Option<PluginUiTree> {
        let engine = self
            .sandbox
            .get()
            .and_then(|s| s.as_ref().ok())
            .map(|s| s.engine().clone());
        let (instance_id, component, rev) = {
            let rec = self.plugins.get(&action.plugin_id)?;
            let &instance_id = rec.ui_instances.get(surface)?;
            let component = rec.component.clone()?;
            let rev = rec.wit_ui_trees.get(surface).map_or(0, |t| t.rev);
            (instance_id, component, rev)
        };
        let mut handle = idle(&component)?;
        if !handle.has_export("ui-events", "on-event") {
            return None;
        }
        let event_val = json!({
            "handler": action.control_id,
            "nodeKey": action.control_id,
            "kind": "press",
            "modifiers": {},
            "payload": { "tag": "none" },
            "rev": { "$big": rev.to_string() },
        });
        let args = [json!({ "$big": instance_id.to_string() }), event_val];
        let res = match &engine {
            Some(eng) => handle.call_export_within("ui-events", "on-event", &args, eng, UI_CALL_DEADLINE_MS),
            None => handle.call_export("ui-events", "on-event", &args),
        };
        drop(handle);
        if let Some(failure) = component_call_failure("ui-events.on-event", &res) {
            let report = self.record_plugin_failure(&action.plugin_id, &failure);
            self.defer_failures([report]);
            return None;
        }
        let rec = self.plugins.get_mut(&action.plugin_id)?;
        apply_component_render_result(rec, surface, instance_id, res, engine.as_ref())
    }

    // =========================================================================
    // Reader Event Dispatch (`reader.wit`)
    // =========================================================================

    /// Dispatches a [`PluginReaderHookEvent`] to all enabled plugins that subscribe to reader
    /// events (matching both camelCase and canonical WIT kebab-case event names) and hold
    /// reader/annotation permissions.
    pub fn dispatch_reader_event(&self, event: &PluginReaderHookEvent) -> Vec<String> {
        let mut responses = Vec::new();
        let event_json = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_owned());
        let normalized_kind = normalize_reader_event_kind(&event.kind);
        let runtime_subs = self
            .shared_imports
            .lock()
            .map(|st| st.reader_subscriptions.clone())
            .unwrap_or_default();

        for rec in self.plugins.values() {
            if !rec.summary.enabled {
                continue;
            }
            let flat_grants = flatten_grants(&rec.grants);
            let has_reader_perm = evaluate_permission_check(&flat_grants, "reader.read")
                || evaluate_permission_check(&flat_grants, "reader.ui")
                || evaluate_permission_check(&flat_grants, "annotations.read");
            if !has_reader_perm {
                continue;
            }

            let subscribes_explicit = rec.static_contributions.iter().any(|c| {
                c.kind == ContributionKind::ReaderEvent
                    && (c.id == "*" || normalize_reader_event_kind(&c.id) == normalized_kind)
            }) || self.runtime_contributions.iter().any(|c| {
                c.plugin_id == rec.summary.id
                    && c.kind == ContributionKind::ReaderEvent
                    && (c.id == "*" || normalize_reader_event_kind(&c.id) == normalized_kind)
            }) || runtime_subs
                .get(&rec.summary.id)
                .is_some_and(|kinds| kinds.iter().any(|k| k == "*" || k == &normalized_kind));

            let has_reader_surface = rec
                .static_contributions
                .iter()
                .any(|c| c.kind == ContributionKind::ReaderButton)
                || evaluate_permission_check(&flat_grants, "reader.ui")
                || evaluate_permission_check(&flat_grants, "annotations.read");

            if !subscribes_explicit && !has_reader_surface {
                continue;
            }

            if let Some(ref wasm_path) = rec.summary.wasm_path {
                let cwasm_path = cwasm_path_for(&self.cache_dir, &rec.summary.id);
                if let Some(wasm_reply) = self.try_exec_wasm_json_export(
                    wasm_path,
                    &cwasm_path,
                    &["on_reader_event", "handle_reader_event"],
                    &event_json,
                ) {
                    responses.push(wasm_reply);
                    continue;
                }
            }

            let snippet = event
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let truncated: String = s.chars().take(60).collect();
                    format!(" \"{truncated}\"")
                })
                .unwrap_or_default();
            responses.push(format!(
                "{}: handled {} on {} p.{}{}",
                rec.summary.id,
                event.kind,
                event.item_key,
                event.page_index + 1,
                snippet
            ));
        }

        responses
    }

    // =========================================================================
    // MCP Tool Registry, Two-Part Consent & Dispatch (`mcp.wit`)
    // =========================================================================

    /// Returns whether the user turned on the per-plugin MCP exposure switch (`mcp.wit`).
    pub fn is_mcp_exposed(&self, id: &str) -> bool {
        self.plugins.get(id).is_some_and(|r| r.mcp_exposed)
    }

    /// Toggles the user's per-plugin MCP exposure switch (persisted in `mcp-exposure.json`).
    pub fn set_mcp_exposed(&mut self, id: &str, exposed: bool) -> Result<bool> {
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        rec.mcp_exposed = exposed;
        self.persist_mcp_exposure();
        Ok(exposed)
    }

    /// Registers a runtime MCP tool for `plugin_id`, enforcing `mcp.expose` grant, schema
    /// validation, and the 64-tool per-plugin limit (`mcp.wit`).
    pub fn register_mcp_tool(
        &mut self,
        plugin_id: &str,
        tool: WitMcpToolDef,
    ) -> Result<(), String> {
        self.require_permission(plugin_id, "mcp.expose")?;
        validate_mcp_tool_def(
            &tool.name,
            &tool.description,
            &tool.input_schema,
            tool.output_schema.as_ref(),
        )?;
        let mut st = self
            .shared_imports
            .lock()
            .map_err(|_| "shared import state poisoned".to_owned())?;
        let static_names: HashSet<String> = st
            .static_mcp_tools
            .get(plugin_id)
            .map(|v| v.iter().map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        let mine = st
            .runtime_mcp_tools
            .entry(plugin_id.to_owned())
            .or_default();
        let mut all_names = static_names;
        all_names.extend(mine.keys().cloned());
        if !all_names.contains(&tool.name) && all_names.len() >= MAX_MCP_TOOLS_PER_PLUGIN {
            return Err(format!(
                "limit-exceeded: at most {MAX_MCP_TOOLS_PER_PLUGIN} tools per plugin"
            ));
        }
        let name = tool.name.clone();
        mine.insert(name.clone(), tool);
        if let Some(rem) = st.removed_static_mcp_tools.get_mut(plugin_id) {
            rem.remove(&name);
        }
        Ok(())
    }

    /// Unregisters a static or runtime MCP tool for `plugin_id` (`mcp.wit`).
    pub fn unregister_mcp_tool(&mut self, plugin_id: &str, name: &str) -> Result<(), String> {
        self.require_permission(plugin_id, "mcp.expose")?;
        let mut st = self
            .shared_imports
            .lock()
            .map_err(|_| "shared import state poisoned".to_owned())?;
        let had_rt = st
            .runtime_mcp_tools
            .get_mut(plugin_id)
            .is_some_and(|m| m.remove(name).is_some());
        let is_static = st
            .static_mcp_tools
            .get(plugin_id)
            .is_some_and(|v| v.iter().any(|t| t.name == name));
        let already_removed = st
            .removed_static_mcp_tools
            .get(plugin_id)
            .is_some_and(|s| s.contains(name));
        if !had_rt && (!is_static || already_removed) {
            return Err(format!("not-found: tool '{name}' is not registered"));
        }
        if is_static {
            st.removed_static_mcp_tools
                .entry(plugin_id.to_owned())
                .or_default()
                .insert(name.to_owned());
        }
        Ok(())
    }

    /// Enumerates all [`PluginMcpToolDef`] tools from enabled plugins that hold `mcp.expose`
    /// (merging manifest static tools and runtime registrations).
    pub fn list_mcp_tools(&self) -> Vec<PluginMcpToolDef> {
        self.list_wit_mcp_tools(false)
            .into_iter()
            .map(|t| t.to_summary())
            .collect()
    }

    /// Enumerates full [`WitMcpToolDef`] records. When `require_exposure_switch` is `true`,
    /// enforces the full `mcp.wit` two-part consent (enabled + `mcp.expose` grant + user
    /// exposure toggle ON).
    pub fn list_wit_mcp_tools(&self, require_exposure_switch: bool) -> Vec<WitMcpToolDef> {
        let st = self.shared_imports.lock().ok();
        let mut out = Vec::new();
        for rec in self.plugins.values() {
            if !rec.summary.enabled {
                continue;
            }
            if require_exposure_switch && !rec.mcp_exposed {
                continue;
            }
            let flat = flatten_grants(&rec.grants);
            if !evaluate_permission_check(&flat, "mcp.expose") {
                continue;
            }
            if let Some(ref shared) = st {
                out.extend(effective_wit_mcp_tools(shared, &rec.summary.id));
            } else {
                out.extend(rec.static_mcp_tools.iter().cloned());
            }
        }
        out
    }

    /// Lists agent-visible MCP tools with `<short-plugin-name>__<tool-name>` prefixed names,
    /// enforcing strict two-part consent (`mcp.expose` granted AND `set_mcp_exposed(id, true)`).
    pub fn list_exposed_mcp_tools(&self) -> Vec<(String, WitMcpToolDef)> {
        self.list_wit_mcp_tools(true)
            .into_iter()
            .map(|t| (prefixed_mcp_tool_name(&t.plugin_id, &t.name), t))
            .collect()
    }

    /// Invokes an exposed plugin MCP tool by its prefixed `<short>__<name>` identifier.
    pub fn invoke_exposed_mcp_tool(
        &mut self,
        prefixed_name: &str,
        args: Value,
    ) -> Result<Value, String> {
        let found = self
            .list_exposed_mcp_tools()
            .into_iter()
            .find(|(exposed, _)| exposed == prefixed_name)
            .map(|(_, def)| (def.plugin_id, def.name))
            .ok_or_else(|| format!("not-found: exposed MCP tool '{prefixed_name}' not found"))?;
        self.invoke_mcp_tool(&found.0, &found.1, args)
    }

    /// Dispatches an MCP tool call (`mcp-handler.on-mcp-call`) to `plugin_id`, enforcing:
    /// 1. Plugin is enabled,
    /// 2. `mcp.expose` capability is granted AND user exposure switch is ON,
    /// 3. Tool is registered and `args` is a JSON object matching required schema keys.
    pub fn invoke_mcp_tool(
        &mut self,
        plugin_id: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<Value, String> {
        let rec = self
            .plugins
            .get(plugin_id)
            .ok_or_else(|| format!("not-found: unknown plugin id '{plugin_id}'"))?;
        if !rec.summary.enabled {
            return Err(format!("unavailable: plugin '{plugin_id}' is disabled"));
        }
        self.require_permission(plugin_id, "mcp.expose")?;
        if !rec.mcp_exposed {
            return Err(format!(
                "permission-denied(mcp.expose): MCP exposure switch is off for '{plugin_id}'"
            ));
        }

        let tool_def = {
            let st = self
                .shared_imports
                .lock()
                .map_err(|_| "shared import state poisoned".to_owned())?;
            effective_wit_mcp_tools(&st, plugin_id)
                .into_iter()
                .find(|t| t.name == tool_name)
                .ok_or_else(|| format!("not-found: tool '{tool_name}' is not registered"))?
        };

        let args_obj = args
            .as_object()
            .ok_or_else(|| "invalid-argument: MCP tool args must be a JSON object".to_owned())?;
        if let Some(required) = tool_def
            .input_schema
            .get("required")
            .and_then(Value::as_array)
        {
            for req_key in required.iter().filter_map(Value::as_str) {
                if !args_obj.contains_key(req_key) {
                    return Err(format!(
                        "invalid-argument: missing required argument '{req_key}' for tool '{tool_name}'"
                    ));
                }
            }
        }

        // 1. Live `zinc:plugin@0.1.0` component `mcp-handler.on-mcp-call(tool, args_json)`.
        let args_json = serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_owned());
        let engine = self
            .is_sandbox_initialized()
            .then(|| self.sandbox_try().map(|s| s.engine().clone()).ok())
            .flatten();
        if let Some(component) = self.plugins.get(plugin_id).and_then(|r| r.component.as_ref()) {
            let Some(mut handle) = idle(component) else {
                return Err(format!(
                    "unavailable: plugin '{plugin_id}' is waiting for the user"
                ));
            };
            if handle.has_export("mcp-handler", "on-mcp-call") {
                let call_args = [
                    Value::String(tool_name.to_owned()),
                    Value::String(args_json),
                ];
                let res = match engine {
                    Some(engine) => handle.call_export_within(
                        "mcp-handler",
                        "on-mcp-call",
                        &call_args,
                        &engine,
                        EVENT_CALL_DEADLINE_MS,
                    ),
                    None => handle.call_export("mcp-handler", "on-mcp-call", &call_args),
                };
                match res {
                    WireResult::Ok(Value::String(s)) => {
                        return Ok(serde_json::from_str(&s).unwrap_or(Value::String(s)));
                    }
                    WireResult::Ok(v) => return Ok(v),
                    WireResult::Err(err) => return Err(format!("{err:?}")),
                }
            }
        }

        // 2. Core-module JSON export (`on_mcp_call`).
        let wasm_candidate = self
            .plugins
            .get(plugin_id)
            .and_then(|r| r.summary.wasm_path.clone());
        if let Some(wasm_path) = wasm_candidate {
            let payload = json!({ "tool": tool_name, "args": args }).to_string();
            let cwasm_path = cwasm_path_for(&self.cache_dir, plugin_id);
            if let Some(reply) = self.try_exec_wasm_json_export(
                &wasm_path,
                &cwasm_path,
                &["on_mcp_call", "handle_mcp_call"],
                &payload,
            ) {
                return Ok(serde_json::from_str(&reply).unwrap_or(Value::String(reply)));
            }
        }

        Err(format!(
            "unavailable: plugin '{plugin_id}' has no compiled WASM binary loaded for tool '{tool_name}'"
        ))
    }

    // =========================================================================
    // Sandboxed Web Extractor (`zinc:plugin/web-extractor@0.1.0`) Dispatch
    // =========================================================================

    /// Registers an in-process [`WebExtractorHandler`] for `plugin_id` (used when a plugin does
    /// not have a live Wasmtime component loaded, or in tests/built-in native extractors).
    pub fn register_web_extractor_handler(
        &mut self,
        plugin_id: impl Into<String>,
        handler: Box<dyn WebExtractorHandler>,
    ) {
        self.web_extractor_handlers.insert(plugin_id.into(), handler);
    }

    /// Removes a previously registered in-process [`WebExtractorHandler`].
    pub fn unregister_web_extractor_handler(&mut self, plugin_id: &str) -> bool {
        self.web_extractor_handlers.remove(plugin_id).is_some()
    }

    /// Returns `true` if `plugin_id` currently has a live component exporting both
    /// `web-extractor.detect` and `web-extractor.extract` (or a registered in-process handler).
    pub fn plugin_has_web_extractor(&self, plugin_id: &str) -> bool {
        let component_has = self
            .plugins
            .get(plugin_id)
            .and_then(|r| r.component.as_ref())
            .and_then(idle)
            .is_some_and(|h| {
                h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_DETECT_FN)
                    && h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_EXTRACT_FN)
            });
        component_has || self.web_extractor_handlers.contains_key(plugin_id)
    }

    /// Lists enabled plugins that participate in `web-extractor` dispatch (either because their
    /// live component exports `web-extractor`, they have a registered handler, they target
    /// `plugin-extractor`, or their manifest declares `web_extractor`), sorted by
    /// `(default_priority ASC, plugin_id ASC)`.
    pub fn list_web_extractors(&self) -> Vec<WebExtractorRegistration> {
        let mut out = Vec::new();
        for rec in self.plugins.values() {
            if !rec.summary.enabled {
                continue;
            }
            let active = self.plugin_has_web_extractor(&rec.summary.id);
            let declared = rec.web_extractor.is_some() || rec.summary.world == "plugin-extractor";
            if !active && !declared {
                continue;
            }
            let (label, url_patterns, default_priority) = match &rec.web_extractor {
                Some(cfg) => (
                    cfg.label.clone().unwrap_or_else(|| rec.summary.name.clone()),
                    cfg.url_patterns.clone(),
                    cfg.priority,
                ),
                None => (
                    rec.summary.name.clone(),
                    Vec::new(),
                    DEFAULT_WEB_EXTRACTOR_PRIORITY,
                ),
            };
            out.push(WebExtractorRegistration {
                plugin_id: rec.summary.id.clone(),
                label,
                url_patterns,
                default_priority,
                active,
            });
        }
        out.sort_by(|a, b| {
            a.default_priority
                .cmp(&b.default_priority)
                .then_with(|| a.plugin_id.cmp(&b.plugin_id))
        });
        out
    }

    /// The document formats of enabled plugins whose program file is on disk, sorted by plugin
    /// id (the first plugin to claim a file type wins).
    pub fn list_document_formats(&self) -> Vec<DocumentFormatRegistration> {
        self.plugins
            .values()
            .filter(|rec| rec.summary.enabled)
            .filter_map(|rec| {
                let config = rec.document_format.clone()?;
                let wasm_path = rec.summary.wasm_path.clone().filter(|p| p.is_file())?;
                Some(DocumentFormatRegistration {
                    plugin_id: rec.summary.id.clone(),
                    plugin_name: rec.summary.name.clone(),
                    config,
                    wasm_path,
                    cwasm_path: format_cwasm_path(&self.cache_dir, &rec.summary.id),
                })
            })
            .collect()
    }

    /// Makes this host keep the process-wide list of document formats (which the attachment
    /// classifier and the reader read) up to date from now on, and publishes it once now. The
    /// app calls this on its own host; other hosts (tests, tools) leave the list alone.
    pub fn publish_document_formats(&mut self) {
        self.publishes_document_formats = true;
        crate::document_format::publish(self.list_document_formats());
    }

    /// Runs `web-extractor.detect` across all enabled plugins using the default per-call deadline
    /// ([`WEB_EXTRACT_DETECT_DEADLINE_MS`]). Plugins that do not export `web-extractor` are skipped
    /// silently; errors and timeouts are isolated per plugin.
    pub fn detect_web_extractors(&mut self, input: &WebExtractInput) -> WebDetectReport {
        self.detect_web_extractors_with_timeout(input, WEB_EXTRACT_DETECT_DEADLINE_MS)
    }

    /// Runs `web-extractor.detect` across all enabled plugins with an explicit wall-clock
    /// `deadline_ms` per plugin call.
    pub fn detect_web_extractors_with_timeout(
        &mut self,
        input: &WebExtractInput,
        deadline_ms: u64,
    ) -> WebDetectReport {
        let mut report = WebDetectReport::default();
        if let Err(msg) = input.validate() {
            report.errors.push(WebExtractFailure {
                plugin_id: "<host>".to_owned(),
                phase: WEB_EXTRACTOR_DETECT_FN.to_owned(),
                message: msg,
                timed_out: false,
            });
            return report;
        }

        let mut candidates: Vec<(u16, String, String)> = Vec::new();
        for rec in self.plugins.values() {
            if !rec.summary.enabled {
                continue;
            }
            if let Some(cfg) = &rec.web_extractor {
                if !url_patterns_match(&cfg.url_patterns, &input.url) {
                    continue;
                }
            }
            let has_component_export = rec.component.as_ref().and_then(idle).is_some_and(|h| {
                h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_DETECT_FN)
                    && h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_EXTRACT_FN)
            });
            let has_handler = self.web_extractor_handlers.contains_key(&rec.summary.id);
            if !has_component_export && !has_handler {
                continue;
            }
            let default_priority = rec
                .web_extractor
                .as_ref()
                .map_or(DEFAULT_WEB_EXTRACTOR_PRIORITY, |c| c.priority);
            let fallback_label = rec
                .web_extractor
                .as_ref()
                .and_then(|c| c.label.clone())
                .unwrap_or_else(|| rec.summary.name.clone());
            candidates.push((default_priority, rec.summary.id.clone(), fallback_label));
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let engine = self
            .is_sandbox_initialized()
            .then(|| self.sandbox_try().map(|s| s.engine().clone()).ok())
            .flatten();
        let call_args = [input.to_wit_json()];

        for (_, plugin_id, fallback_label) in candidates {
            let component_res = self
                .plugins
                .get(&plugin_id)
                .and_then(|rec| rec.component.as_ref())
                .and_then(idle)
                .filter(|h| {
                    h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_DETECT_FN)
                        && h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_EXTRACT_FN)
                })
                .map(|mut handle| match engine.as_ref() {
                    Some(engine) => handle.call_export_within(
                        WEB_EXTRACTOR_IFACE,
                        WEB_EXTRACTOR_DETECT_FN,
                        &call_args,
                        engine,
                        deadline_ms,
                    ),
                    None => {
                        handle.call_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_DETECT_FN, &call_args)
                    }
                });

            let parsed = if let Some(wire_res) = component_res {
                wire_result_to_detect(wire_res)
            } else if let Some(handler) = self.web_extractor_handlers.get_mut(&plugin_id) {
                handler.detect(input)
            } else {
                continue;
            };

            match parsed {
                Ok(Some(det)) => {
                    let label = det.label.clone().unwrap_or(fallback_label);
                    report.matches.push(WebDetectMatch {
                        plugin_id,
                        label,
                        result: det,
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    if let Some(failure) = err.into_failure(&plugin_id, WEB_EXTRACTOR_DETECT_FN) {
                        report.errors.push(failure);
                    }
                }
            }
        }

        sort_detect_matches(&mut report.matches);
        report
    }

    /// Runs `web-extractor.detect` on a single enabled plugin using the default deadline
    /// ([`WEB_EXTRACT_DETECT_DEADLINE_MS`]). Returns `Ok(None)` when the plugin is disabled,
    /// does not match the URL pre-filter, does not export `web-extractor`, or declines the page.
    pub fn detect_web_with_plugin(
        &mut self,
        plugin_id: &str,
        input: &WebExtractInput,
    ) -> Result<Option<WebDetectResult>, WebExtractFailure> {
        self.detect_web_with_plugin_timeout(plugin_id, input, WEB_EXTRACT_DETECT_DEADLINE_MS)
    }

    /// Runs `web-extractor.detect` on a single enabled plugin with an explicit wall-clock
    /// `deadline_ms`.
    pub fn detect_web_with_plugin_timeout(
        &mut self,
        plugin_id: &str,
        input: &WebExtractInput,
        deadline_ms: u64,
    ) -> Result<Option<WebDetectResult>, WebExtractFailure> {
        if let Err(msg) = input.validate() {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_DETECT_FN.to_owned(),
                message: msg,
                timed_out: false,
            });
        }
        let Some(rec) = self.plugins.get(plugin_id) else {
            return Ok(None);
        };
        if !rec.summary.enabled {
            return Ok(None);
        }
        if let Some(cfg) = &rec.web_extractor {
            if !url_patterns_match(&cfg.url_patterns, &input.url) {
                return Ok(None);
            }
        }

        let engine = self
            .is_sandbox_initialized()
            .then(|| self.sandbox_try().map(|s| s.engine().clone()).ok())
            .flatten();
        let call_args = [input.to_wit_json()];

        let component_res = self
            .plugins
            .get(plugin_id)
            .and_then(|rec| rec.component.as_ref())
            .and_then(idle)
            .filter(|h| {
                h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_DETECT_FN)
                    && h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_EXTRACT_FN)
            })
            .map(|mut handle| match engine.as_ref() {
                Some(engine) => handle.call_export_within(
                    WEB_EXTRACTOR_IFACE,
                    WEB_EXTRACTOR_DETECT_FN,
                    &call_args,
                    engine,
                    deadline_ms,
                ),
                None => {
                    handle.call_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_DETECT_FN, &call_args)
                }
            });

        let parsed = if let Some(wire_res) = component_res {
            wire_result_to_detect(wire_res)
        } else if let Some(handler) = self.web_extractor_handlers.get_mut(plugin_id) {
            handler.detect(input)
        } else {
            return Ok(None);
        };

        match parsed {
            Ok(opt) => Ok(opt),
            Err(err) => match err.into_failure(plugin_id, WEB_EXTRACTOR_DETECT_FN) {
                Some(failure) => Err(failure),
                None => Ok(None),
            },
        }
    }

    /// Runs `web-extractor.extract` on a single enabled plugin using the default deadline
    /// ([`WEB_EXTRACT_DEADLINE_MS`]).
    pub fn extract_web_with_plugin(
        &mut self,
        plugin_id: &str,
        input: &WebExtractInput,
    ) -> Result<Vec<WebExtractedItem>, WebExtractFailure> {
        self.extract_web_with_plugin_timeout(plugin_id, input, WEB_EXTRACT_DEADLINE_MS)
    }

    /// Runs `web-extractor.extract` on a single enabled plugin with an explicit wall-clock
    /// `deadline_ms`.
    pub fn extract_web_with_plugin_timeout(
        &mut self,
        plugin_id: &str,
        input: &WebExtractInput,
        deadline_ms: u64,
    ) -> Result<Vec<WebExtractedItem>, WebExtractFailure> {
        if let Err(msg) = input.validate() {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: msg,
                timed_out: false,
            });
        }
        let Some(rec) = self.plugins.get(plugin_id) else {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: format!("unknown plugin id: {plugin_id}"),
                timed_out: false,
            });
        };
        if !rec.summary.enabled {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: format!("plugin '{plugin_id}' is disabled"),
                timed_out: false,
            });
        }

        let engine = self
            .is_sandbox_initialized()
            .then(|| self.sandbox_try().map(|s| s.engine().clone()).ok())
            .flatten();
        let call_args = [input.to_wit_json()];

        let component_res = self
            .plugins
            .get(plugin_id)
            .and_then(|rec| rec.component.as_ref())
            .and_then(idle)
            .filter(|h| h.has_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_EXTRACT_FN))
            .map(|mut handle| match engine.as_ref() {
                Some(engine) => handle.call_export_within(
                    WEB_EXTRACTOR_IFACE,
                    WEB_EXTRACTOR_EXTRACT_FN,
                    &call_args,
                    engine,
                    deadline_ms,
                ),
                None => {
                    handle.call_export(WEB_EXTRACTOR_IFACE, WEB_EXTRACTOR_EXTRACT_FN, &call_args)
                }
            });

        let parsed = if let Some(wire_res) = component_res {
            wire_result_to_extracted_items(wire_res)
        } else if let Some(handler) = self.web_extractor_handlers.get_mut(plugin_id) {
            handler.extract(input)
        } else {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: format!("plugin '{plugin_id}' does not export web-extractor"),
                timed_out: false,
            });
        };

        match parsed {
            Ok(items) => {
                if items.len() > MAX_EXTRACTED_ITEMS {
                    return Err(WebExtractFailure {
                        plugin_id: plugin_id.to_owned(),
                        phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                        message: format!(
                            "returned {} items, exceeding cap of {MAX_EXTRACTED_ITEMS}",
                            items.len()
                        ),
                        timed_out: false,
                    });
                }
                for item in &items {
                    if let Err(msg) = item.parsed_item() {
                        return Err(WebExtractFailure {
                            plugin_id: plugin_id.to_owned(),
                            phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                            message: msg,
                            timed_out: false,
                        });
                    }
                }
                Ok(items)
            }
            Err(err) => Err(err
                .into_failure(plugin_id, WEB_EXTRACTOR_EXTRACT_FN)
                .unwrap_or_else(|| WebExtractFailure {
                    plugin_id: plugin_id.to_owned(),
                    phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                    message: format!("plugin '{plugin_id}' does not export web-extractor"),
                    timed_out: false,
                })),
        }
    }

    /// Runs priority-sorted detection across all enabled plugins, then invokes `extract` on the
    /// highest-priority matching plugins until one succeeds with non-empty items.
    pub fn extract_web_best(&mut self, input: &WebExtractInput) -> WebExtractBestReport {
        self.extract_web_best_with_timeout(
            input,
            WEB_EXTRACT_DETECT_DEADLINE_MS,
            WEB_EXTRACT_DEADLINE_MS,
        )
    }

    /// Runs priority-sorted detection + extraction with explicit per-call deadlines.
    pub fn extract_web_best_with_timeout(
        &mut self,
        input: &WebExtractInput,
        detect_deadline_ms: u64,
        extract_deadline_ms: u64,
    ) -> WebExtractBestReport {
        let detect_report = self.detect_web_extractors_with_timeout(input, detect_deadline_ms);
        let mut errors = detect_report.errors;

        for matched in detect_report.matches {
            match self.extract_web_with_plugin_timeout(
                &matched.plugin_id,
                input,
                extract_deadline_ms,
            ) {
                Ok(items) if !items.is_empty() => {
                    return WebExtractBestReport {
                        outcome: Some(WebExtractOutcome {
                            plugin_id: matched.plugin_id,
                            label: matched.label,
                            detect: matched.result,
                            items,
                            skipped_errors: errors.clone(),
                        }),
                        errors,
                    };
                }
                Ok(_) => {}
                Err(failure) => {
                    errors.push(failure);
                }
            }
        }

        WebExtractBestReport {
            outcome: None,
            errors,
        }
    }

    /// Attempts to execute a core Wasm linear-memory JSON entrypoint (`alloc(i32)->i32`,
    /// `<export>(i32, i32)->i64` packed `(ptr << 32) | len`, and `memory`) inside the
    /// fuel- and memory-limited [`WasmSandboxEngine`]. Returns `None` if the binary is a
    /// component or does not expose the JSON ABI, allowing clean fallback to manifest UI.
    fn try_exec_wasm_json_export(
        &self,
        wasm_path: &Path,
        cache_path: &Path,
        export_names: &[&str],
        input_json: &str,
    ) -> Option<String> {
        let bytes = fs::read(wasm_path).ok()?;
        if WasmSandboxEngine::detect_wasm_kind(&bytes).ok()? != WasmArtifactKind::Module {
            return None;
        }
        let sandbox = self.sandbox_try().ok()?;
        let module = sandbox.load_module_cached(wasm_path, cache_path).ok()?;
        let mut store = sandbox.new_store().ok()?;
        let linker = Linker::new(sandbox.engine());
        let instance = linker.instantiate(&mut store, &module).ok()?;
        let memory = instance.get_memory(&mut store, "memory")?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "alloc")
            .ok()?;

        let mut entrypoint = None;
        for name in export_names {
            if let Ok(f) = instance.get_typed_func::<(i32, i32), i64>(&mut store, name) {
                entrypoint = Some(f);
                break;
            }
        }
        let run = entrypoint?;

        let input_bytes = input_json.as_bytes();
        let len = i32::try_from(input_bytes.len()).ok()?;
        let ptr = alloc.call(&mut store, len).ok()?;
        if ptr < 0 {
            return None;
        }
        memory.write(&mut store, ptr as usize, input_bytes).ok()?;
        let packed = run.call(&mut store, (ptr, len)).ok()? as u64;
        let out_ptr = (packed >> 32) as usize;
        let out_len = (packed & 0xffff_ffff) as usize;
        if out_len > 4 * 1024 * 1024 {
            return None;
        }
        let mut out_buf = vec![0u8; out_len];
        memory.read(&store, out_ptr, &mut out_buf).ok()?;
        String::from_utf8(out_buf).ok()
    }

    fn sync_shared_runtime_contributions(&mut self) {
        if let Ok(st) = self.shared_imports.lock() {
            for (id, users) in &st.user_prefs {
                if let Some(rec) = self.plugins.get_mut(id) {
                    rec.user_prefs = users.clone();
                }
            }
        }
    }

    fn persist_enabled_state(&self) {
        // Every change of the on/off state passes through here, so this is where the reader
        // learns which file types plugins open now.
        if self.publishes_document_formats {
            crate::document_format::publish(self.list_document_formats());
        }
        let Some(state_path) = self.state_file.as_deref() else {
            return;
        };
        let map: BTreeMap<&str, bool> = self
            .plugins
            .iter()
            .map(|(k, v)| (k.as_str(), v.summary.enabled))
            .collect();
        let _ = write_json_atomic(state_path, &map);
    }

    /// Copies a plugin's live grants into its `grants.json` record, so a grant or revoke made
    /// outside the install prompt is saved and a later update starts from it. `seen` stays as it
    /// was: a plugin nobody approved is still pending after a restart.
    fn sync_grant_record(&mut self, id: &str) {
        let Some(rec) = self.plugins.get(id) else {
            return;
        };
        let granted = crate::plugin_grants::flatten_permission_ids(&rec.grants);
        self.grant_records.entry(id.to_owned()).or_default().granted = granted;
    }

    /// Writes `grants.json` in the `{granted, seen}` shape of the old app (one record per plugin
    /// the user has decided about), so the "already shown" ids and pending approvals survive a
    /// restart.
    fn persist_grants(&self) {
        let Some(grants_path) = self.grants_file.as_deref() else {
            return;
        };
        let _ = crate::plugin_grants::save_grants_file(grants_path, &self.grant_records);
    }

    fn persist_mcp_exposure(&self) {
        let Some(path) = self.mcp_exposure_file.as_deref() else {
            return;
        };
        let map: BTreeMap<&str, bool> = self
            .plugins
            .iter()
            .filter(|(_, v)| v.mcp_exposed)
            .map(|(k, _)| (k.as_str(), true))
            .collect();
        let _ = write_json_atomic(path, &map);
    }
}

impl LoadedPluginRecord {
    fn effective_prefs(&self) -> BTreeMap<String, Value> {
        let mut merged = self.default_prefs.clone();
        for (k, v) in &self.user_prefs {
            merged.insert(k.clone(), v.clone());
        }
        merged
    }
}

// ============================================================================
// Helpers: Manifest Loading, Prefs, Grants, Sandboxed FS, Net Host Rules
// ============================================================================

fn component_call_failure(callback: &str, res: &WireResult) -> Option<String> {
    match res {
        WireResult::Err(WireError::Trap { message, .. }) => {
            Some(format!("It stopped in {callback}: {message}"))
        }
        WireResult::Err(WireError::Timeout { ms, phase }) => {
            Some(format!("It did not finish {callback} within {ms} ms ({phase})."))
        }
        WireResult::Err(WireError::Reentrant { message, .. }) => Some(message.clone()),
        _ => None,
    }
}

fn apply_component_render_result(
    rec: &mut LoadedPluginRecord,
    surface: &str,
    instance_id: u64,
    res: WireResult,
    engine: Option<&wasmtime::Engine>,
) -> Option<PluginUiTree> {
    let WireResult::Ok(val) = res else {
        return None;
    };
    let parsed: WitRenderResult = serde_json::from_value(val).ok()?;
    let title = rec.summary.name.clone();
    match parsed.content {
        WitContentUpdate::Unchanged => rec.ui_trees.get(surface).cloned(),
        WitContentUpdate::Json(raw_tree) => {
            let wit_tree: WitUiTree = serde_json::from_str(&raw_tree).ok()?;
            wit_tree.validate().ok()?;
            let lowered = wit_tree.to_plugin_ui_tree(&rec.summary.id, surface, &title)?;
            rec.wit_ui_trees.insert(surface.to_owned(), wit_tree);
            rec.ui_trees.insert(surface.to_owned(), lowered.clone());
            Some(lowered)
        }
        WitContentUpdate::Patch(raw_patch) => {
            let patch: WitPatchSet = serde_json::from_str(&raw_patch).ok()?;
            let needs_resync = match rec.wit_ui_trees.get_mut(surface) {
                Some(existing) => existing.apply_patch(&patch).is_err(),
                None => true,
            };
            if needs_resync {
                let args = [json!({ "$big": instance_id.to_string() })];
                let resync = rec.component.as_ref().and_then(idle).and_then(|mut handle| {
                    handle.has_export("ui-events", "resync").then(|| match engine {
                        Some(eng) => handle.call_export_within(
                            "ui-events",
                            "resync",
                            &args,
                            eng,
                            UI_CALL_DEADLINE_MS,
                        ),
                        None => handle.call_export("ui-events", "resync", &args),
                    })
                });
                return apply_component_render_result(rec, surface, instance_id, resync?, engine);
            }
            let wit_tree = rec.wit_ui_trees.get(surface)?;
            let lowered = wit_tree.to_plugin_ui_tree(&rec.summary.id, surface, &title)?;
            rec.ui_trees.insert(surface.to_owned(), lowered.clone());
            Some(lowered)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn load_plugin_record(
    plugin_dir: &Path,
    manifest_path: &Path,
    cache_dir: &Path,
    prefs_dir: Option<&Path>,
    is_sample: bool,
    saved_enabled: &HashMap<String, bool>,
    saved_grants: &crate::plugin_grants::GrantMap,
    saved_mcp_exposure: &HashMap<String, bool>,
) -> Result<LoadedPluginRecord> {
    let raw = zn_i18n::read_file_bounded(manifest_path, zn_i18n::MAX_MANIFEST_JSON_BYTES)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let manifest: PluginManifest = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse PluginManifest {}", manifest_path.display()))?;
    let full_json: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse JSON {}", manifest_path.display()))?;
    // The id names folders and files: an arbitrary one could point outside the plugin folders.
    if !is_valid_plugin_id(&manifest.id) {
        bail!("invalid plugin id '{}'", manifest.id);
    }

    let declared = declared_permissions(&manifest);
    let groups = describe_permissions(&manifest, None);
    let description = full_json
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            full_json
                .get("description_l10n")
                .and_then(Value::as_str)
                .map(|k| format!("l10n:{k}"))
        });
    let author = full_json
        .get("author")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let language = full_json
        .pointer("/main/language")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let is_language_pack = full_json.get("language_pack").is_some();
    if is_language_pack {
        validate_plugin_manifest_json(&raw, plugin_dir)?;
    }
    let world = if is_language_pack {
        "language-pack".to_owned()
    } else {
        full_json
            .pointer("/main/world")
            .and_then(Value::as_str)
            .unwrap_or("plugin")
            .to_owned()
    };
    let wasm_path = if is_language_pack {
        None
    } else {
        let wasm_rel = full_json
            .pointer("/main/wasm")
            .and_then(Value::as_str)
            .unwrap_or("plugin.wasm");
        let candidate_wasm = plugin_dir.join(wasm_rel);
        candidate_wasm.is_file().then_some(candidate_wasm)
    };
    // A plugin that only opens a file type is compiled by the reader's own engine, into its own file.
    let cwasm_candidate = if world == "plugin-format" {
        format_cwasm_path(cache_dir, &manifest.id)
    } else {
        cwasm_path_for(cache_dir, &manifest.id)
    };
    let aot_cached = cwasm_candidate.is_file();
    let cwasm_path = aot_cached.then_some(cwasm_candidate);

    let requested_enabled = if is_language_pack {
        // Language packs are active only when explicitly enabled in `state.json` (set by the
        // installer or the Plugins toggle), so a folder copied into `plugins/` never turns on.
        saved_enabled.get(&manifest.id).copied().unwrap_or(false)
    } else {
        saved_enabled
            .get(&manifest.id)
            .copied()
            .unwrap_or(!is_sample)
    };
    let grant_record = saved_grants.get(&manifest.id);
    let required = required_ids(&declared);
    let pending_approval: Vec<String> = required
        .into_iter()
        .filter(|id| {
            grant_record.is_none_or(|record| !record.has_seen(id) && !record.is_granted(id))
        })
        .collect();
    let grants = grant_record
        .map(|record| record.grants_for(&declared))
        .unwrap_or_default();
    let enabled = requested_enabled && pending_approval.is_empty();
    let mcp_exposed = saved_mcp_exposure
        .get(&manifest.id)
        .copied()
        .unwrap_or(false);

    let static_contributions = extract_manifest_contributions(&manifest.id, &full_json);
    let static_mcp_tools = extract_manifest_mcp_tools(&manifest.id, &full_json);
    let default_prefs = extract_default_prefs(&full_json);
    let user_prefs = prefs_dir
        .and_then(|d| load_plugin_prefs_file(d, &manifest.id))
        .unwrap_or_default();
    let summary = PluginSummary {
        id: manifest.id.clone(),
        name: if manifest.name.is_empty() {
            manifest.id.clone()
        } else {
            manifest.name.clone()
        },
        version: manifest.version.clone(),
        enabled,
        description,
        author,
        language,
        world,
        permissions: groups,
        declared_permissions: declared,
        aot_cached,
        wasm_path,
        cwasm_path,
        plugin_dir: plugin_dir.to_path_buf(),
        is_sample,
        pending_approval,
    };

    let web_extractor = WebExtractorManifestConfig::parse_from_manifest(&full_json);
    let document_format = match DocumentFormatManifestConfig::parse_from_manifest(&full_json) {
        Ok(cfg) => cfg,
        Err(reason) => {
            log::warn!("plugin '{}': ignoring its document_format block: {reason}", manifest.id);
            None
        }
    };

    Ok(LoadedPluginRecord {
        summary,
        manifest,
        raw_manifest: full_json,
        static_contributions,
        static_mcp_tools,
        web_extractor,
        document_format,
        default_prefs,
        user_prefs,
        grants,
        mcp_exposed,
        ui_trees: BTreeMap::new(),
        wit_ui_trees: BTreeMap::new(),
        ui_instances: BTreeMap::new(),
        last_status_note: None,
        component: None,
        requested_enabled,
    })
}

fn flatten_grants(grants: &Grants) -> Vec<String> {
    let mut out = Vec::with_capacity(grants.capabilities.len() + grants.net_hosts.len());
    out.extend(grants.capabilities.iter().cloned());
    for h in &grants.net_hosts {
        out.push(format!("{}{h}", zn_plugin_sup::NET_PREFIX));
    }
    out
}

fn enforce_net_host_rules(allowed_hosts: &[String], url: &str) -> Result<NetHostMatch, String> {
    if let Some(port) = extract_url_port(url) {
        if FORBIDDEN_LOCAL_PORTS.contains(&port) {
            return Err(format!(
                "permission-denied(net.hosts): port {port} is reserved for Zinc/Zotero"
            ));
        }
    }
    match_net_host(allowed_hosts, url).ok_or_else(|| {
        format!("permission-denied(net.hosts): URL '{url}' is not in granted net.hosts")
    })
}

fn extract_url_port(url: &str) -> Option<u16> {
    let (_, rest) = url.trim().split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    let port_part = if let Some(after_bracket) = hostport.strip_prefix('[') {
        let (_, tail) = after_bracket.split_once(']')?;
        tail.strip_prefix(':')?
    } else {
        hostport.split_once(':')?.1
    };
    port_part.parse::<u16>().ok()
}

fn effective_wit_mcp_tools(st: &SharedImportState, plugin_id: &str) -> Vec<WitMcpToolDef> {
    let removed = st.removed_static_mcp_tools.get(plugin_id);
    let mut merged: BTreeMap<String, WitMcpToolDef> = BTreeMap::new();
    if let Some(statics) = st.static_mcp_tools.get(plugin_id) {
        for t in statics {
            if !removed.is_some_and(|r| r.contains(&t.name)) {
                merged.insert(t.name.clone(), t.clone());
            }
        }
    }
    if let Some(rt) = st.runtime_mcp_tools.get(plugin_id) {
        for (k, v) in rt {
            merged.insert(k.clone(), v.clone());
        }
    }
    merged.into_values().collect()
}

fn parse_wit_mcp_tool_arg(plugin_id: &str, raw: &Value) -> Result<WitMcpToolDef, String> {
    let name = raw
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "tool-def missing name".to_owned())?;
    let description = raw
        .get("description")
        .and_then(Value::as_str)
        .ok_or_else(|| "tool-def missing description".to_owned())?;
    let input_schema = match raw.get("inputSchema").or_else(|| raw.get("input_schema")) {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s)
            .map_err(|e| format!("invalid input-schema JSON: {e}"))?,
        Some(v) if v.is_object() => v.clone(),
        _ => return Err("tool-def missing input-schema".to_owned()),
    };
    let output_schema = match raw.get("outputSchema").or_else(|| raw.get("output_schema")) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(
            serde_json::from_str::<Value>(s)
                .map_err(|e| format!("invalid output-schema JSON: {e}"))?,
        ),
        Some(v) if v.is_object() => Some(v.clone()),
        _ => return Err("invalid output-schema".to_owned()),
    };
    validate_mcp_tool_def(name, description, &input_schema, output_schema.as_ref())?;
    let ann = raw
        .get("annotations")
        .and_then(|v| serde_json::from_value::<PluginMcpToolAnnotations>(v.clone()).ok())
        .unwrap_or_default();
    Ok(WitMcpToolDef {
        plugin_id: plugin_id.to_owned(),
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema,
        output_schema,
        annotations: ann,
    })
}

fn is_valid_pref_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn pref_value_kind(v: &Value) -> Option<&'static str> {
    if v.is_boolean() {
        Some("flag")
    } else if v.as_i64().is_some_and(|n| i32::try_from(n).is_ok()) {
        Some("integer")
    } else if v.is_string() {
        Some("text")
    } else {
        None
    }
}

fn validate_pref_write(
    key: &str,
    val: &Value,
    defaults: &BTreeMap<String, Value>,
    user_prefs: &BTreeMap<String, Value>,
) -> std::result::Result<(), (&'static str, String)> {
    if !is_valid_pref_key(key) {
        return Err((
            "invalid-argument",
            format!("bad pref key '{key}' (1 to 128 of A-Z a-z 0-9 . _ -)"),
        ));
    }
    let kind = pref_value_kind(val).ok_or_else(|| {
        (
            "invalid-argument",
            format!("pref '{key}': value must be bool, 32-bit integer, or string"),
        )
    })?;
    if let Some(s) = val.as_str() {
        if s.len() > MAX_PREF_TEXT_BYTES {
            return Err((
                "limit-exceeded",
                format!("pref '{key}': text value exceeds {MAX_PREF_TEXT_BYTES} bytes"),
            ));
        }
    }
    if let Some(def) = defaults.get(key) {
        let def_kind = pref_value_kind(def).unwrap_or("unknown");
        if def_kind != kind {
            return Err((
                "invalid-argument",
                format!("pref '{key}' has default type '{def_kind}'; cannot set '{kind}'"),
            ));
        }
    }
    if !user_prefs.contains_key(key) && user_prefs.len() >= MAX_PREF_KEYS {
        return Err((
            "limit-exceeded",
            format!("at most {MAX_PREF_KEYS} prefs per plugin"),
        ));
    }
    Ok(())
}

fn value_to_wit_pref(v: &Value) -> Option<Value> {
    if let Some(b) = v.as_bool() {
        Some(json!({ "tag": "flag", "val": b }))
    } else if let Some(n) = v.as_i64().and_then(|n| i32::try_from(n).ok()) {
        Some(json!({ "tag": "integer", "val": n }))
    } else {
        v.as_str().map(|s| json!({ "tag": "text", "val": s }))
    }
}

fn wit_pref_to_value(v: &Value) -> Result<Value, String> {
    let tag = v
        .get("tag")
        .and_then(Value::as_str)
        .ok_or_else(|| "expected pref-value {tag, val}".to_owned())?;
    let inner = v.get("val").unwrap_or(&Value::Null);
    match tag {
        "flag" => inner
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| "expected bool for pref-value::flag".to_owned()),
        "integer" => inner
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(|n| json!(n))
            .ok_or_else(|| "expected 32-bit int for pref-value::integer".to_owned()),
        "text" => inner
            .as_str()
            .map(|s| Value::String(s.to_owned()))
            .ok_or_else(|| "expected string for pref-value::text".to_owned()),
        other => Err(format!("unknown pref-value tag '{other}'")),
    }
}

fn collect_pref_entries(
    defaults: Option<&BTreeMap<String, Value>>,
    users: Option<&BTreeMap<String, Value>>,
    prefix: Option<&str>,
) -> Vec<PluginPrefEntry> {
    let mut keys = std::collections::BTreeSet::new();
    if let Some(d) = defaults {
        for k in d.keys() {
            keys.insert(k.clone());
        }
    }
    if let Some(u) = users {
        for k in u.keys() {
            keys.insert(k.clone());
        }
    }
    keys.into_iter()
        .filter(|k| prefix.is_none_or(|p| k.starts_with(p)))
        .filter_map(|k| {
            if let Some(v) = users.and_then(|u| u.get(&k)) {
                Some(PluginPrefEntry {
                    key: k,
                    value: v.clone(),
                    user_set: true,
                })
            } else {
                defaults.and_then(|d| d.get(&k)).map(|v| PluginPrefEntry {
                    key: k,
                    value: v.clone(),
                    user_set: false,
                })
            }
        })
        .collect()
}

fn resolve_sandboxed_fs_path(
    st: &SharedImportState,
    plugin_id: &str,
    path_ref: &Value,
    write: bool,
) -> std::result::Result<PathBuf, ComponentImportError> {
    let root_tag = path_ref
        .pointer("/root/tag")
        .and_then(Value::as_str)
        .ok_or_else(|| ComponentImportError::invalid_argument("missing fs.path-ref root"))?;
    let rel = path_ref.get("path").and_then(Value::as_str).unwrap_or("");
    if rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.split('/').any(|seg| seg == "..")
    {
        return Err(ComponentImportError::invalid_argument(format!(
            "illegal relative path '{rel}'"
        )));
    }
    let base = match root_tag {
        "bundled" => {
            if write {
                return Err(ComponentImportError::wit(
                    "read-only",
                    "bundled root is read-only",
                ));
            }
            st.plugin_dirs
                .get(plugin_id)
                .cloned()
                .ok_or_else(|| ComponentImportError::not_found("plugin bundled dir missing"))?
        }
        "data" => st
            .data_root
            .as_ref()
            .map(|d| d.join(safe_plugin_filename(plugin_id)))
            .ok_or_else(|| ComponentImportError::unavailable("plugin data root not configured"))?,
        "temp" => st
            .temp_root
            .as_ref()
            .map(|d| d.join(safe_plugin_filename(plugin_id)))
            .ok_or_else(|| ComponentImportError::unavailable("plugin temp root not configured"))?,
        other => {
            return Err(ComponentImportError::not_found(format!(
                "unknown or ungranted fs root '{other}'"
            )));
        }
    };
    Ok(if rel.is_empty() { base } else { base.join(rel) })
}

fn current_platform_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        _ => "linux",
    }
}

fn extract_default_prefs(full_json: &Value) -> BTreeMap<String, Value> {
    let mut prefs = BTreeMap::new();
    if let Some(obj) = full_json.get("default_prefs").and_then(Value::as_object) {
        for (k, v) in obj {
            prefs.insert(k.clone(), v.clone());
        }
    }
    prefs
}

fn extract_manifest_mcp_tools(plugin_id: &str, full_json: &Value) -> Vec<WitMcpToolDef> {
    let mut out = Vec::new();
    let Some(tools) = full_json.pointer("/mcp/tools").and_then(Value::as_array) else {
        return out;
    };
    for tool in tools.iter().take(MAX_MCP_TOOLS_PER_PLUGIN) {
        let Some(name) = tool.get("name").and_then(Value::as_str) else {
            continue;
        };
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let input_schema = tool
            .get("input_schema")
            .or_else(|| tool.get("inputSchema"))
            .cloned()
            .unwrap_or_else(default_mcp_input_schema);
        let output_schema = tool
            .get("output_schema")
            .or_else(|| tool.get("outputSchema"))
            .cloned();
        if validate_mcp_tool_def(name, description, &input_schema, output_schema.as_ref()).is_err()
        {
            continue;
        }
        let annotations = tool
            .get("annotations")
            .and_then(|a| serde_json::from_value::<PluginMcpToolAnnotations>(a.clone()).ok())
            .unwrap_or_default();
        out.push(WitMcpToolDef {
            plugin_id: plugin_id.to_owned(),
            name: name.to_owned(),
            description: description.to_owned(),
            input_schema,
            output_schema,
            annotations,
        });
    }
    out
}

fn extract_control_value(payload: &Value, current: Option<&Value>) -> Value {
    if let Some(b) = payload
        .as_bool()
        .or_else(|| payload.get("checked").and_then(Value::as_bool))
    {
        return Value::Bool(b);
    }
    if let Some(s) = payload
        .as_str()
        .or_else(|| payload.get("value").and_then(Value::as_str))
        .or_else(|| payload.get("text").and_then(Value::as_str))
    {
        return Value::String(s.to_owned());
    }
    if let Some(v) = payload.get("value") {
        return v.clone();
    }
    if let Some(Value::Bool(prev)) = current {
        return Value::Bool(!*prev);
    }
    payload.clone()
}

fn parse_wasm_ui_tree_output(raw: &str, plugin_id: &str, surface: &str) -> Option<PluginUiTree> {
    if let Ok(tree) = serde_json::from_str::<PluginUiTree>(raw) {
        return Some(tree);
    }
    if let Ok(wit_tree) = serde_json::from_str::<WitUiTree>(raw) {
        if wit_tree.validate().is_ok() {
            if let Some(lowered) = wit_tree.to_plugin_ui_tree(plugin_id, surface, plugin_id) {
                return Some(lowered);
            }
        }
    }
    let val: Value = serde_json::from_str(raw).ok()?;
    let root = PluginUiNode::from_manifest_value(&val)?;
    Some(PluginUiTree {
        plugin_id: plugin_id.to_owned(),
        surface: surface.to_owned(),
        title: plugin_id.to_owned(),
        root,
    })
}

fn extract_manifest_contributions(plugin_id: &str, full_json: &Value) -> Vec<PluginContribution> {
    let mut out = Vec::new();
    if let Some(contributes) = full_json.get("contributes").and_then(Value::as_object) {
        for (key, kind) in [
            ("commands", ContributionKind::Command),
            ("menus", ContributionKind::Menu),
            ("item_pane_sections", ContributionKind::ItemPaneSection),
            ("columns", ContributionKind::Column),
            ("preference_panes", ContributionKind::PreferencePane),
            ("reader_buttons", ContributionKind::ReaderButton),
        ] {
            if let Some(arr) = contributes.get(key).and_then(Value::as_array) {
                for entry in arr {
                    let Some(id) = entry.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    out.push(PluginContribution {
                        plugin_id: plugin_id.to_owned(),
                        kind,
                        id: id.to_owned(),
                        title: entry
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        title_l10n: entry
                            .get("title_l10n")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        icon: entry.get("icon").and_then(Value::as_str).map(str::to_owned),
                        accelerator: entry
                            .get("accelerator")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        when: entry.get("when").and_then(Value::as_str).map(str::to_owned),
                        metadata: entry.clone(),
                    });
                }
            }
        }
        if let Some(events) = contributes.get("reader_events").and_then(Value::as_array) {
            for ev in events.iter().filter_map(Value::as_str) {
                out.push(PluginContribution {
                    plugin_id: plugin_id.to_owned(),
                    kind: ContributionKind::ReaderEvent,
                    id: ev.to_owned(),
                    title: None,
                    title_l10n: None,
                    icon: None,
                    accelerator: None,
                    when: Some("reader".to_owned()),
                    metadata: json!({ "event": ev }),
                });
            }
        }
        if let Some(schemes) = contributes.get("uri_schemes").and_then(Value::as_array) {
            for scheme in schemes.iter().filter_map(Value::as_str) {
                out.push(PluginContribution {
                    plugin_id: plugin_id.to_owned(),
                    kind: ContributionKind::UriScheme,
                    id: scheme.to_owned(),
                    title: None,
                    title_l10n: None,
                    icon: None,
                    accelerator: None,
                    when: None,
                    metadata: json!({ "scheme": scheme }),
                });
            }
        }
    }

    if let Some(tools) = full_json.pointer("/mcp/tools").and_then(Value::as_array) {
        for tool in tools {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            out.push(PluginContribution {
                plugin_id: plugin_id.to_owned(),
                kind: ContributionKind::McpTool,
                id: name.to_owned(),
                title: tool
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                title_l10n: None,
                icon: None,
                accelerator: None,
                when: Some("mcp".to_owned()),
                metadata: tool.clone(),
            });
        }
    }

    out
}

fn safe_plugin_filename(plugin_id: &str) -> String {
    plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A plugin built only to open a file type (world `plugin-format`). It has no startup work: the
/// reader makes its instances when a document of that type is opened (`crate::document_format`).
fn is_document_format_only(rec: &LoadedPluginRecord) -> bool {
    rec.summary.world == "plugin-format"
}

fn cwasm_path_for(cache_dir: &Path, plugin_id: &str) -> PathBuf {
    let safe_name: String = plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    cache_dir.join(format!("{safe_name}.cwasm"))
}

fn prefs_file_for(prefs_dir: &Path, plugin_id: &str) -> PathBuf {
    prefs_dir.join(format!("{}.json", safe_plugin_filename(plugin_id)))
}

fn load_plugin_prefs_file(prefs_dir: &Path, plugin_id: &str) -> Option<BTreeMap<String, Value>> {
    let path = prefs_file_for(prefs_dir, plugin_id);
    let raw = fs::read_to_string(path).ok()?;
    let map: BTreeMap<String, Value> = serde_json::from_str(&raw).ok()?;
    let filtered = map
        .into_iter()
        .filter(|(k, v)| is_valid_pref_key(k) && pref_value_kind(v).is_some())
        .collect();
    Some(filtered)
}

fn persist_plugin_prefs_file(
    prefs_dir: &Path,
    plugin_id: &str,
    prefs: &BTreeMap<String, Value>,
) -> Result<()> {
    let path = prefs_file_for(prefs_dir, plugin_id);
    write_json_atomic(&path, prefs)
}

fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let raw = serde_json::to_string_pretty(value)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &raw)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).or_else(|_| fs::write(path, &raw))?;
    Ok(())
}

/// Supports both `gpui-rs` flat `{ "<id>": true }` and Bun AOT `{ "plugins": { "<id>": { "enabled": true } } }`.
fn load_enabled_map(path: &Path) -> Option<HashMap<String, bool>> {
    let raw = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let obj = val.as_object()?;
    if let Some(plugins_obj) = obj.get("plugins").and_then(Value::as_object) {
        let mut out = HashMap::new();
        for (id, entry) in plugins_obj {
            if let Some(b) = entry.get("enabled").and_then(Value::as_bool) {
                out.insert(id.clone(), b);
            }
        }
        return Some(out);
    }
    let mut out = HashMap::new();
    for (id, v) in obj {
        if let Some(b) = v.as_bool() {
            out.insert(id.clone(), b);
        }
    }
    Some(out)
}

fn load_bool_map(path: &Path) -> Option<HashMap<String, bool>> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Where compiled plugins are kept.
fn plugin_cache_dir() -> PathBuf {
    if cfg!(test) {
        std::env::temp_dir().join("zn-wasm-runtime-test-plugin-cache")
    } else {
        default_cwasm_cache_dir().join("plugins")
    }
}

/// Default directory where user-installed plugins (including data-only language packs) live.
pub fn default_user_plugins_dir() -> Option<PathBuf> {
    user_plugins_dir()
}

/// Registers only the data-only language packs inside `plugins_root` that are explicitly enabled
/// in `<plugins_root>/state.json` and pass full language-pack validation.
///
/// Follows the exact same activation rule as [`PluginHostRuntime`], so fast startup and separate
/// prompt/upgrade windows (which have no plugin host) never activate disabled or copied-in packs.
pub fn load_enabled_language_packs_from_dir(plugins_root: &Path) -> usize {
    if !plugins_root.is_dir() {
        return 0;
    }
    let Some(saved_enabled) = load_enabled_map(&plugins_root.join("state.json")) else {
        return 0;
    };
    if !saved_enabled.values().any(|&on| on) {
        return 0;
    }

    let mut scan_dirs = Vec::new();
    let installed_sub = plugins_root.join("installed");
    if installed_sub.is_dir() {
        scan_dirs.push(installed_sub);
    }
    scan_dirs.push(plugins_root.to_path_buf());

    let mut seen_ids = std::collections::HashSet::new();
    let mut loaded = 0usize;
    for dir in scan_dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let plugin_dir = entry.path();
            if !plugin_dir.is_dir() {
                continue;
            }
            let manifest_path = plugin_dir.join("manifest.json");
            if !manifest_path.is_file() {
                continue;
            }
            let Ok(raw) =
                zn_i18n::read_file_bounded(&manifest_path, zn_i18n::MAX_MANIFEST_JSON_BYTES)
            else {
                continue;
            };
            let Ok(full_json) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if full_json.get("language_pack").is_none() {
                continue;
            }
            let Some(id) = full_json.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !is_valid_plugin_id(id) || !seen_ids.insert(id.to_owned()) {
                continue;
            }
            if saved_enabled.get(id).copied() != Some(true) {
                continue;
            }
            if validate_plugin_manifest_json(&raw, &plugin_dir).is_err() {
                continue;
            }
            if zn_i18n::load_pack_from_dir(&plugin_dir, zn_i18n::PackTrust::ThirdParty).is_ok() {
                loaded += 1;
            }
        }
    }
    loaded
}

/// This crate's own tests never get the user's folders from the environment, so nothing they do can reach a
/// real one: they pass temporary folders to [`PluginHostRuntime::discover_in`].
#[cfg(test)]
fn user_plugins_dir() -> Option<PathBuf> {
    None
}

#[cfg(not(test))]
fn user_plugins_dir() -> Option<PathBuf> {
    use zn_base::util::platform_dirs::{DirInput, data_dir};

    if let Ok(env_dir) = std::env::var("ZN_PLUGINS_DIR") {
        if !env_dir.trim().is_empty() {
            return Some(PathBuf::from(env_dir));
        }
    }
    if let Some(dir) = zn_base::util::platform_dirs::data_dir_override() {
        return Some(dir.join("zotero-next").join("plugins"));
    }
    let folder_in = |dir: String| {
        let dir = PathBuf::from(dir);
        dir.is_absolute()
            .then(|| dir.join("zotero-next").join("plugins"))
    };
    let input = DirInput::default();
    let current = folder_in(data_dir(&input))?;
    #[cfg(target_os = "macos")]
    let current = {
        let as_on_linux = DirInput {
            platform: Some("linux".to_owned()),
            ..input
        };
        match folder_in(data_dir(&as_on_linux)) {
            Some(old) => moved_plugins_dir(old, current),
            None => current,
        }
    };
    Some(current)
}

/// Until 0.9.4 Zinc kept plugins on a Mac where Linux has them. Moves that folder, with the plugins' settings
/// and data, to `current`. Returns the folder to use, which is still `old` when it could not be moved.
#[cfg(any(test, target_os = "macos"))]
fn moved_plugins_dir(old: PathBuf, current: PathBuf) -> PathBuf {
    if current.exists() || !old.is_dir() {
        return current;
    }
    let moved = match current.parent() {
        Some(parent) => fs::create_dir_all(parent).and_then(|()| fs::rename(&old, &current)),
        None => Ok(()),
    };
    match moved {
        // Another Zinc can have moved it in the meantime.
        Err(err) if !current.exists() => {
            log::warn!("could not move {} to {}: {err}", old.display(), current.display());
            old
        }
        _ => current,
    }
}

#[cfg(test)]
fn bun_aot_plugins_dir() -> Option<PathBuf> {
    None
}

/// Bun AOT plugin root (`%APPDATA%\zotero-next-gpui\plugins`, `plugin-host/src/package/layout.ts`).
#[cfg(not(test))]
fn bun_aot_plugins_dir() -> Option<PathBuf> {
    if std::env::var("ZN_PLUGINS_DIR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return None;
    }
    // `ZN_CONFIG_DIR` (an isolated run) is the app config folder as-is.
    if let Some(dir) = zn_base::util::platform_dirs::config_dir_override() {
        let dir = dir.join("plugins");
        return dir.is_dir().then_some(dir);
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        if !app_data.trim().is_empty() {
            let dir = PathBuf::from(app_data)
                .join("zotero-next-gpui")
                .join("plugins");
            if dir.is_dir() {
                return Some(dir);
            }
        }
    }
    None
}

/// Marks that the old build's plugins were copied into this folder.
const LEGACY_IMPORT_MARKER: &str = ".legacy-imported";

/// Copies the old build's plugin packages into `current`, once. After that the old folder is never read, so an
/// update or uninstall here stays. A plugin `current` already has (in any version) is left alone.
fn import_legacy_plugins(legacy: &Path, current: &Path) {
    let marker = current.join(LEGACY_IMPORT_MARKER);
    if marker.exists() {
        return;
    }
    let packages = |root: &Path| -> Vec<(String, PathBuf)> {
        [root.join("installed"), root.to_path_buf()]
            .iter()
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flat_map(|entries| entries.flatten())
            .filter_map(|entry| {
                let dir = entry.path();
                let raw = fs::read_to_string(dir.join("manifest.json")).ok()?;
                let manifest: Value = serde_json::from_str(&raw).ok()?;
                let id = manifest.get("id")?.as_str()?.to_owned();
                is_valid_plugin_id(&id).then_some((id, dir))
            })
            .collect()
    };
    let have: HashSet<String> = packages(current).into_iter().map(|(id, _)| id).collect();
    // The flat layout comes last and is the newer one, so it replaces an `installed/<id>` copy.
    let wanted: BTreeMap<String, PathBuf> = packages(legacy)
        .into_iter()
        .filter(|(id, _)| !have.contains(id))
        .collect();
    for (id, source) in wanted {
        let name = safe_plugin_filename(&id);
        let dest = current.join(&name);
        if dest.exists() {
            continue;
        }
        let staging = current.join(format!(".import-{name}"));
        let copied = copy_plugin_dir_safe(&source, &staging)
            .and_then(|()| fs::rename(&staging, &dest).map_err(Into::into));
        if let Err(err) = copied {
            log::warn!("could not bring over the plugin '{id}' from the old version: {err:#}");
            if staging.exists() {
                if let Err(err) = fs::remove_dir_all(&staging) {
                    log::warn!("could not remove {}: {err}", staging.display());
                }
            }
        }
    }
    if let Err(err) = fs::create_dir_all(current).and_then(|()| fs::write(&marker, b"")) {
        log::warn!("could not write {}: {err}", marker.display());
    }
}

fn find_samples_plugins_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("plugin-api").join("samples"));
        if let Some(p1) = cwd.parent() {
            candidates.push(p1.join("plugin-api").join("samples"));
            if let Some(p2) = p1.parent() {
                candidates.push(p2.join("plugin-api").join("samples"));
                if let Some(p3) = p2.parent() {
                    candidates.push(p3.join("plugin-api").join("samples"));
                }
            }
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        candidates.push(repo_root.join("plugin-api").join("samples"));
    }
    candidates.into_iter().find(|p| p.is_dir())
}

// ============================================================================
// Plugin Package Validation, Safe Copy, and Pure-Rust ZIP + RFC 1951 Deflate
// ============================================================================

const MAX_ZIP_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ZIP_EXTRACTED_BYTES: usize = 128 * 1024 * 1024;
const MAX_ZIP_ENTRY_BYTES: usize = 64 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 4_096;

fn is_valid_plugin_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 || id.contains("..") {
        return false;
    }
    if let Some((local, domain)) = id.split_once('@') {
        return !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
            && domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    }
    // GUID in braces: `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`
    if let Some(inner) = id.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        let parts: Vec<&str> = inner.split('-').collect();
        if parts.len() == 5
            && parts[0].len() == 8
            && parts[1].len() == 4
            && parts[2].len() == 4
            && parts[3].len() == 4
            && parts[4].len() == 12
        {
            return parts
                .iter()
                .all(|p| p.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }
    false
}

fn is_valid_semver_basic(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts = core.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(c), None) => {
            !a.is_empty()
                && !b.is_empty()
                && !c.is_empty()
                && a.bytes().all(|x| x.is_ascii_digit())
                && b.bytes().all(|x| x.is_ascii_digit())
                && c.bytes().all(|x| x.is_ascii_digit())
        }
        _ => false,
    }
}

/// Validates and normalizes a relative path inside a plugin package or ZIP archive.
/// Rejects absolute paths, drive letters, NUL bytes, backslashes, and `..` traversal.
fn sanitize_relative_package_path(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() || raw.contains('\0') || raw.contains(':') {
        bail!("invalid package path '{raw}'");
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        bail!("absolute package path is not allowed: '{raw}'");
    }
    let normalized = raw.replace('\\', "/");
    let mut out = PathBuf::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            bail!("path traversal '..' is not allowed in plugin package: '{raw}'");
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty() {
        bail!("empty package path '{raw}'");
    }
    Ok(out)
}

fn validate_plugin_manifest_json(
    raw: &str,
    plugin_root: &Path,
) -> Result<(PluginManifest, Value, Option<PathBuf>)> {
    let full_json: Value = serde_json::from_str(raw).context("manifest.json is not valid JSON")?;
    if !full_json.is_object() {
        bail!("manifest.json must be a JSON object");
    }
    let manifest_version = full_json
        .get("manifest_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("manifest.json missing integer manifest_version"))?;
    if manifest_version != 1 {
        bail!("unsupported manifest_version {manifest_version} (expected 1)");
    }

    let manifest: PluginManifest =
        serde_json::from_value(full_json.clone()).context("invalid plugin manifest structure")?;

    if !is_valid_plugin_id(&manifest.id) {
        bail!(
            "invalid plugin id '{}': expected an email-style id (e.g. name@example.org) or {{GUID}}",
            manifest.id
        );
    }
    let trimmed_name = manifest.name.trim();
    if trimmed_name.is_empty() || trimmed_name.len() > 80 {
        bail!("manifest.json must specify a non-empty name (1..=80 characters)");
    }
    if !is_valid_semver_basic(manifest.version.trim()) {
        bail!(
            "invalid plugin version '{}': expected semantic version (e.g. 1.0.0)",
            manifest.version
        );
    }

    // Data-only language pack: no WASM code, no permissions, no executable contributions.
    if let Some(lp_val) = full_json.get("language_pack") {
        for forbidden in [
            "main",
            "entry",
            "permissions",
            "optional_permissions",
            "mcp",
            "web_extractor",
            "document_format",
            "contributes",
        ] {
            if full_json.get(forbidden).is_some() {
                bail!("language pack manifest must not declare '{forbidden}'");
            }
        }
        let block: zn_i18n::LanguagePackManifestBlock = serde_json::from_value(lp_val.clone())
            .context("invalid language_pack block in manifest.json")?;
        let norm_locale = zn_i18n::normalize_locale_tag(&block.locale)
            .ok_or_else(|| anyhow::anyhow!("invalid language_pack.locale '{}'", block.locale))?;
        if zn_i18n::is_reserved_third_party_locale(&norm_locale) {
            bail!(
                "locale '{norm_locale}' is reserved for Zinc's built-in language and cannot be replaced by a third-party language pack"
            );
        }
        let cat_rel = sanitize_relative_package_path(&block.catalog)
            .with_context(|| format!("invalid language_pack.catalog path '{}'", block.catalog))?;
        if cat_rel.extension().and_then(|e| e.to_str()) != Some("json") {
            bail!(
                "language_pack.catalog '{}' must be a .json file",
                cat_rel.display()
            );
        }
        let full_cat = plugin_root.join(&cat_rel);
        if !full_cat.is_file() {
            bail!(
                "language_pack.catalog '{}' not found in package",
                cat_rel.display()
            );
        }
        let canon_root = fs::canonicalize(plugin_root).with_context(|| {
            format!(
                "failed to resolve plugin package root {}",
                plugin_root.display()
            )
        })?;
        let canon_cat = fs::canonicalize(&full_cat).with_context(|| {
            format!(
                "failed to resolve language_pack.catalog {}",
                full_cat.display()
            )
        })?;
        if !canon_cat.starts_with(&canon_root) {
            bail!(
                "language_pack.catalog '{}' escapes the package directory",
                cat_rel.display()
            );
        }
        if package_contains_wasm_file(&canon_root) {
            bail!("language pack must not contain any .wasm files");
        }
        let raw_cat = zn_i18n::read_file_bounded(&canon_cat, zn_i18n::MAX_PACK_JSON_BYTES)
            .with_context(|| format!("failed to read {}", canon_cat.display()))?;
        let info = zn_i18n::LanguageInfo {
            locale: norm_locale,
            native_name: block.native_name.clone(),
            english_name: if block.english_name.is_empty() {
                block.native_name.clone()
            } else {
                block.english_name.clone()
            },
            direction: zn_i18n::resolve_pack_direction(&block),
            trust: zn_i18n::PackTrust::ThirdParty,
            review_status: block.review_status,
            plugin_id: Some(manifest.id.clone()),
            pack_name: Some(trimmed_name.to_owned()),
        };
        zn_i18n::validate_and_compile_pack(&raw_cat, info)
            .map_err(|e| anyhow::anyhow!("invalid language pack catalog: {e}"))?;
        return Ok((manifest, full_json, None));
    }

    let wasm_rel_str = full_json
        .pointer("/main/wasm")
        .and_then(Value::as_str)
        .or_else(|| full_json.get("entry").and_then(Value::as_str))
        .ok_or_else(|| anyhow::anyhow!("manifest.json missing main.wasm entry"))?;
    let wasm_rel = sanitize_relative_package_path(wasm_rel_str)
        .with_context(|| format!("invalid main.wasm path '{wasm_rel_str}'"))?;
    if wasm_rel.extension().and_then(|e| e.to_str()) != Some("wasm") {
        bail!("plugin entry '{}' must be a .wasm file", wasm_rel.display());
    }

    let full_wasm = plugin_root.join(&wasm_rel);
    if !full_wasm.is_file() {
        bail!("plugin entry '{}' not found in package", wasm_rel.display());
    }
    let canon_root = fs::canonicalize(plugin_root).with_context(|| {
        format!(
            "failed to resolve plugin package root {}",
            plugin_root.display()
        )
    })?;
    let canon_wasm = fs::canonicalize(&full_wasm)
        .with_context(|| format!("failed to resolve plugin entry {}", full_wasm.display()))?;
    if !canon_wasm.starts_with(&canon_root) {
        bail!(
            "plugin entry '{}' escapes the plugin package directory",
            wasm_rel.display()
        );
    }

    // Validate all declared & optional permissions through `zn-plugin-sup`.
    let declared = declared_permissions(&manifest);
    for cap in declared
        .capabilities
        .iter()
        .chain(declared.optional_capabilities.iter())
    {
        if !is_known_capability(cap) && !is_supported_host_capability(cap) {
            bail!("manifest declares unknown permission capability '{cap}'");
        }
    }
    for host in declared
        .net_hosts
        .iter()
        .chain(declared.optional_net_hosts.iter())
    {
        zn_plugin_sup::parse_host_entry(host)
            .map_err(|e| anyhow::anyhow!("manifest declares invalid net host '{host}': {e}"))?;
    }

    Ok((manifest, full_json, Some(wasm_rel)))
}

fn package_contains_wasm_file(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if package_contains_wasm_file(&p) {
                return true;
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wasm"))
        {
            return true;
        }
    }
    false
}

fn copy_plugin_dir_safe(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)
        .with_context(|| format!("failed to create directory {}", dst.display()))?;
    for entry in
        fs::read_dir(src).with_context(|| format!("failed to read directory {}", src.display()))?
    {
        let entry = entry?;
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if name_str == "." || name_str == ".." {
            continue;
        }
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            bail!(
                "symbolic links are not allowed in plugin packages: {}",
                src_path.display()
            );
        }
        let dst_path = dst.join(&file_name);
        if meta.is_dir() {
            copy_plugin_dir_safe(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

fn is_zip_archive(bytes: &[u8]) -> bool {
    bytes.len() >= 22 && (bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06"))
}

struct ExtractedZipEntry {
    rel_path: String,
    data: Vec<u8>,
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16> {
    let slice = bytes
        .get(off..off + 2)
        .ok_or_else(|| anyhow::anyhow!("truncated zip archive"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32> {
    let slice = bytes
        .get(off..off + 4)
        .ok_or_else(|| anyhow::anyhow!("truncated zip archive"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn parse_zip_entries(bytes: &[u8]) -> Result<Vec<ExtractedZipEntry>> {
    if bytes.len() > MAX_ZIP_ARCHIVE_BYTES {
        bail!("plugin archive exceeds maximum allowed size");
    }
    if bytes.len() < 22 {
        bail!("file is not a valid ZIP archive");
    }

    // Locate End of Central Directory (EOCD) signature `0x06054b50`.
    let min_eocd = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut pos = bytes.len() - 22;
    loop {
        if read_u32_le(bytes, pos)? == 0x0605_4b50 {
            let comment_len = read_u16_le(bytes, pos + 20)? as usize;
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
        if pos == min_eocd {
            break;
        }
        pos -= 1;
    }
    let eocd = eocd_pos.ok_or_else(|| anyhow::anyhow!("invalid ZIP archive: missing EOCD"))?;

    let entry_count = read_u16_le(bytes, eocd + 10)? as usize;
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd + 16)? as usize;
    if entry_count == 0xffff || cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff {
        bail!("ZIP64 plugin archives are not supported");
    }
    if entry_count > MAX_ZIP_ENTRIES {
        bail!("plugin archive contains too many entries ({entry_count})");
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| anyhow::anyhow!("corrupt ZIP central directory"))?;
    if cd_end > eocd {
        bail!("corrupt ZIP central directory bounds");
    }

    let mut entries = Vec::with_capacity(entry_count);
    let mut total_uncompressed: usize = 0;
    let mut cursor = cd_offset;
    for _ in 0..entry_count {
        if cursor + 46 > cd_end || read_u32_le(bytes, cursor)? != 0x0201_4b50 {
            bail!("corrupt ZIP central directory header");
        }
        let flags = read_u16_le(bytes, cursor + 8)?;
        if (flags & 0x0001) != 0 {
            bail!("encrypted ZIP plugin archives are not supported");
        }
        let method = read_u16_le(bytes, cursor + 10)?;
        let expected_crc = read_u32_le(bytes, cursor + 16)?;
        let comp_size = read_u32_le(bytes, cursor + 20)? as usize;
        let uncomp_size = read_u32_le(bytes, cursor + 24)? as usize;
        let name_len = read_u16_le(bytes, cursor + 28)? as usize;
        let extra_len = read_u16_le(bytes, cursor + 30)? as usize;
        let comment_len = read_u16_le(bytes, cursor + 32)? as usize;
        let local_offset = read_u32_le(bytes, cursor + 42)? as usize;

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        let next_cursor = name_end + extra_len + comment_len;
        if next_cursor > cd_end {
            bail!("truncated ZIP central directory entry");
        }
        let raw_name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| anyhow::anyhow!("plugin archive entry name is not valid UTF-8"))?;
        cursor = next_cursor;

        // Skip directory entries (still validate against path traversal first!).
        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
            let trimmed = raw_name.trim_end_matches(['/', '\\']);
            if !trimmed.is_empty() {
                let _ = sanitize_relative_package_path(trimmed)?;
            }
            continue;
        }
        let _ = sanitize_relative_package_path(raw_name)?;

        if uncomp_size > MAX_ZIP_ENTRY_BYTES {
            bail!("plugin archive entry '{raw_name}' exceeds size limit");
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncomp_size)
            .ok_or_else(|| anyhow::anyhow!("plugin archive exceeds unpacked size limit"))?;
        if total_uncompressed > MAX_ZIP_EXTRACTED_BYTES {
            bail!("plugin archive exceeds maximum unpacked size limit");
        }

        if local_offset + 30 > cd_offset || read_u32_le(bytes, local_offset)? != 0x0403_4b50 {
            bail!("corrupt ZIP local file header for '{raw_name}'");
        }
        let local_name_len = read_u16_le(bytes, local_offset + 26)? as usize;
        let local_extra_len = read_u16_le(bytes, local_offset + 28)? as usize;
        let data_start = local_offset + 30 + local_name_len + local_extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| anyhow::anyhow!("truncated ZIP entry data for '{raw_name}'"))?;
        if data_end > cd_offset {
            bail!("ZIP entry data overlaps central directory for '{raw_name}'");
        }
        let comp_slice = &bytes[data_start..data_end];

        let data = match method {
            0 => {
                if comp_size != uncomp_size {
                    bail!("corrupt stored ZIP entry '{raw_name}'");
                }
                comp_slice.to_vec()
            }
            8 => inflate_raw_deflate(comp_slice, uncomp_size)?,
            other => bail!("unsupported ZIP compression method {other} for '{raw_name}'"),
        };
        if data.len() != uncomp_size {
            bail!(
                "ZIP entry '{raw_name}' unpacked size mismatch (expected {uncomp_size}, got {})",
                data.len()
            );
        }
        if crc32_ieee(&data) != expected_crc {
            bail!("ZIP entry '{raw_name}' failed CRC-32 check");
        }

        entries.push(ExtractedZipEntry {
            rel_path: raw_name.replace('\\', "/"),
            data,
        });
    }

    Ok(entries)
}

fn extract_plugin_zip(bytes: &[u8], dest_dir: &Path) -> Result<()> {
    let entries = parse_zip_entries(bytes)?;
    if entries.is_empty() {
        bail!("plugin archive is empty");
    }

    // Support both root-level `manifest.json` and single top-level wrapper folder `<dir>/manifest.json`.
    let has_root_manifest = entries.iter().any(|e| {
        sanitize_relative_package_path(&e.rel_path)
            .ok()
            .is_some_and(|p| p == Path::new("manifest.json"))
    });
    let strip_prefix: Option<String> = if has_root_manifest {
        None
    } else {
        let mut common_top: Option<String> = None;
        let mut all_share_top = true;
        for e in &entries {
            let clean = sanitize_relative_package_path(&e.rel_path)?;
            let mut comps = clean.components();
            let first = comps.next().and_then(|c| c.as_os_str().to_str());
            let has_second = comps.next().is_some();
            if let (Some(top), true) = (first, has_second) {
                match &common_top {
                    None => common_top = Some(top.to_owned()),
                    Some(prev) if prev == top => {}
                    Some(_) => {
                        all_share_top = false;
                        break;
                    }
                }
            } else {
                all_share_top = false;
                break;
            }
        }
        if all_share_top {
            common_top.filter(|top| {
                let expected = PathBuf::from(top).join("manifest.json");
                entries.iter().any(|e| {
                    sanitize_relative_package_path(&e.rel_path)
                        .ok()
                        .is_some_and(|p| p == expected)
                })
            })
        } else {
            None
        }
    };

    for entry in entries {
        let clean = sanitize_relative_package_path(&entry.rel_path)?;
        let rel = if let Some(ref top) = strip_prefix {
            clean
                .strip_prefix(top)
                .map(Path::to_path_buf)
                .unwrap_or(clean)
        } else {
            clean
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, &entry.data)
            .with_context(|| format!("failed to extract {}", rel.display()))?;
    }
    Ok(())
}

// ---- Pure-Rust RFC 1951 raw DEFLATE decoder (BTYPE 0, 1, 2) ----

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_count: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn ensure_bits(&mut self, n: u8) -> Result<()> {
        while self.bit_count < n {
            let Some(&b) = self.data.get(self.byte_pos) else {
                bail!("unexpected end of compressed deflate stream");
            };
            self.byte_pos += 1;
            self.bit_buf |= (b as u32) << self.bit_count;
            self.bit_count += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure_bits(n)?;
        let val = self.bit_buf & ((1u32 << n) - 1);
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    fn read_bit(&mut self) -> Result<u32> {
        self.read_bits(1)
    }

    fn align_byte(&mut self) {
        let drop = self.bit_count % 8;
        self.bit_buf >>= drop;
        self.bit_count -= drop;
    }

    fn read_aligned_bytes(&mut self, len: usize) -> Result<Vec<u8>> {
        self.align_byte();
        let mut out = Vec::with_capacity(len);
        while self.bit_count >= 8 && out.len() < len {
            out.push((self.bit_buf & 0xff) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
        let rem = len - out.len();
        if rem > 0 {
            let end = self
                .byte_pos
                .checked_add(rem)
                .ok_or_else(|| anyhow::anyhow!("deflate stored block length overflow"))?;
            let slice = self
                .data
                .get(self.byte_pos..end)
                .ok_or_else(|| anyhow::anyhow!("truncated deflate stored block"))?;
            out.extend_from_slice(slice);
            self.byte_pos = end;
        }
        Ok(out)
    }
}

struct CanonicalHuffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl CanonicalHuffman {
    fn from_lengths(lengths: &[u8]) -> Result<Self> {
        let mut counts = [0u16; 16];
        let mut max_len = 0usize;
        for &len in lengths {
            if len > 15 {
                bail!("invalid Huffman code length {len}");
            }
            if len > 0 {
                counts[len as usize] += 1;
                max_len = max_len.max(len as usize);
            }
        }
        if max_len == 0 {
            return Ok(Self {
                counts,
                symbols: Vec::new(),
            });
        }
        let mut left: i32 = 1;
        for &c in &counts[1..=15] {
            left = (left << 1) - (c as i32);
            if left < 0 {
                bail!("oversubscribed Huffman table");
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for bits in 1..=15 {
            offsets[bits] = total;
            total += counts[bits] as usize;
        }
        let mut symbols = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize];
                symbols[idx] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16> {
        let mut code: u32 = 0;
        let mut first: u32 = 0;
        let mut index: usize = 0;
        for len in 1..=15 {
            code |= reader.read_bit()?;
            let count = self.counts[len] as u32;
            if code < first + count {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        bail!("invalid Huffman symbol in deflate stream")
    }
}

fn inflate_raw_deflate(input: &[u8], max_output: usize) -> Result<Vec<u8>> {
    const LENGTH_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LENGTH_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut reader = BitReader::new(input);
    let mut out = Vec::with_capacity(max_output.min(64 * 1024));

    loop {
        let bfinal = reader.read_bit()?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                let hdr = reader.read_aligned_bytes(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if (len as u16) != !nlen {
                    bail!("corrupt stored deflate block (LEN/NLEN mismatch)");
                }
                if out.len() + len > max_output {
                    bail!("deflate output exceeds declared size limit");
                }
                let raw = reader.read_aligned_bytes(len)?;
                out.extend_from_slice(&raw);
            }
            1 | 2 => {
                let (litlen_table, dist_table) = if btype == 1 {
                    let mut litlen = [0u8; 288];
                    litlen[0..=143].fill(8);
                    litlen[144..=255].fill(9);
                    litlen[256..=279].fill(7);
                    litlen[280..=287].fill(8);
                    let dist = [5u8; 32];
                    (
                        CanonicalHuffman::from_lengths(&litlen)?,
                        CanonicalHuffman::from_lengths(&dist)?,
                    )
                } else {
                    let hlit = reader.read_bits(5)? as usize + 257;
                    let hdist = reader.read_bits(5)? as usize + 1;
                    let hclen = reader.read_bits(4)? as usize + 4;
                    if hlit > 286 || hdist > 30 {
                        bail!("invalid dynamic Huffman header counts");
                    }
                    let mut cl_lens = [0u8; 19];
                    for i in 0..hclen {
                        cl_lens[CL_ORDER[i]] = reader.read_bits(3)? as u8;
                    }
                    let cl_table = CanonicalHuffman::from_lengths(&cl_lens)?;
                    let total_codes = hlit + hdist;
                    let mut all_lens = Vec::with_capacity(total_codes);
                    while all_lens.len() < total_codes {
                        let sym = cl_table.decode(&mut reader)?;
                        match sym {
                            0..=15 => all_lens.push(sym as u8),
                            16 => {
                                let prev = *all_lens
                                    .last()
                                    .ok_or_else(|| anyhow::anyhow!("invalid RLE code 16"))?;
                                let repeat = reader.read_bits(2)? as usize + 3;
                                if all_lens.len() + repeat > total_codes {
                                    bail!("dynamic Huffman code lengths overflow");
                                }
                                all_lens.resize(all_lens.len() + repeat, prev);
                            }
                            17 => {
                                let repeat = reader.read_bits(3)? as usize + 3;
                                if all_lens.len() + repeat > total_codes {
                                    bail!("dynamic Huffman code lengths overflow");
                                }
                                all_lens.resize(all_lens.len() + repeat, 0);
                            }
                            18 => {
                                let repeat = reader.read_bits(7)? as usize + 11;
                                if all_lens.len() + repeat > total_codes {
                                    bail!("dynamic Huffman code lengths overflow");
                                }
                                all_lens.resize(all_lens.len() + repeat, 0);
                            }
                            _ => bail!("invalid code-length symbol {sym}"),
                        }
                    }
                    (
                        CanonicalHuffman::from_lengths(&all_lens[..hlit])?,
                        CanonicalHuffman::from_lengths(&all_lens[hlit..])?,
                    )
                };

                loop {
                    let sym = litlen_table.decode(&mut reader)?;
                    match sym {
                        0..=255 => {
                            if out.len() >= max_output {
                                bail!("deflate output exceeds declared size limit");
                            }
                            out.push(sym as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let idx = (sym - 257) as usize;
                            let length = LENGTH_BASE[idx] as usize
                                + reader.read_bits(LENGTH_EXTRA[idx])? as usize;
                            let dist_sym = dist_table.decode(&mut reader)? as usize;
                            if dist_sym >= DIST_BASE.len() {
                                bail!("invalid deflate distance symbol {dist_sym}");
                            }
                            let distance = DIST_BASE[dist_sym] as usize
                                + reader.read_bits(DIST_EXTRA[dist_sym])? as usize;
                            if distance == 0 || distance > out.len() {
                                bail!("invalid deflate backreference distance {distance}");
                            }
                            if out.len() + length > max_output {
                                bail!("deflate output exceeds declared size limit");
                            }
                            for _ in 0..length {
                                let b = out[out.len() - distance];
                                out.push(b);
                            }
                        }
                        _ => bail!("invalid deflate literal/length symbol {sym}"),
                    }
                }
            }
            _ => bail!("invalid deflate block type {btype}"),
        }
        if bfinal != 0 {
            break;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{base64_decode, base64_encode, component_val_to_json};
    use wasmtime::component::Val;

    #[test]
    fn plugins_of_an_older_mac_version_are_moved_once() {
        let home = std::env::temp_dir().join(format!("zn-moved-plugins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let (old, current) = (home.join("old").join("plugins"), home.join("new").join("plugins"));
        assert_eq!(moved_plugins_dir(old.clone(), current.clone()), current);
        assert!(!current.exists(), "nothing to move");

        fs::create_dir_all(old.join("data")).unwrap();
        fs::write(old.join("grants.json"), "mine").unwrap();
        assert_eq!(moved_plugins_dir(old.clone(), current.clone()), current);
        assert_eq!(fs::read_to_string(current.join("grants.json")).unwrap(), "mine");
        assert!(current.join("data").is_dir() && !old.exists());

        // An older version that ran again does not replace what is in use.
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("grants.json"), "older").unwrap();
        assert_eq!(moved_plugins_dir(old, current.clone()), current);
        assert_eq!(fs::read_to_string(current.join("grants.json")).unwrap(), "mine");
        fs::remove_dir_all(&home).unwrap();
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("zn-wasm-runtime-{tag}-{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn a_plugin_asks_before_it_reads_the_clipboard() {
        use crate::host_bridge::{set_app_in_focus, ClipboardContent, FOCUS_IN_TESTS, PluginClipboardBackend};
        use crate::host_ui::{UiAction, UiAnswer};

        struct Copied;
        impl PluginClipboardBackend for Copied {
            fn read(&self) -> std::result::Result<ClipboardContent, String> {
                Ok(ClipboardContent { text: Some("copied".to_owned()), ..Default::default() })
            }
            fn write(&self, _: &ClipboardContent) -> std::result::Result<(), String> {
                Ok(())
            }
        }
        let _focus = FOCUS_IN_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        set_app_in_focus(true);
        let ui = PluginUiHost::new();
        let state = SharedImportState {
            grants: HashMap::from([(
                "p".to_owned(),
                Grants { capabilities: vec!["clipboard.read".to_owned()], ..Default::default() },
            )]),
            host_context: Some(PluginHostContext::in_memory().with_clipboard_backend(Arc::new(Copied))),
            ui_host: ui.clone(),
            ..Default::default()
        };
        let dispatcher = InProcessHostDispatcher { state: Arc::new(Mutex::new(state)) };
        let read = || dispatcher.call_import("p", "clipboard", "read", &[]);
        assert!(read().is_err(), "nobody can answer in a call that may not wait");

        let asked = Arc::new(Mutex::new(Vec::new()));
        let answer = |accepted: bool| {
            let asked = asked.clone();
            ui.set_responder(Some(Arc::new(move |_: &str, action: &UiAction| match action {
                UiAction::Confirm { confirm, .. } => {
                    asked.lock().unwrap().push(confirm.message.clone());
                    Some(UiAnswer::Confirm { accepted, checkbox: false })
                }
                _ => None,
            })));
        };
        answer(false);
        assert!(read().is_err());
        answer(true);
        assert_eq!(read().unwrap()["text"], "copied");
        assert_eq!(read().unwrap()["text"], "copied");
        set_app_in_focus(false);
        assert_eq!(asked.lock().unwrap().len(), 2, "no question once it is allowed");
    }

    #[test]
    fn document_format_plugins_are_listed_but_not_started() {
        let tmp = temp_test_dir("document-format");
        let dir = tmp.join("mock-format");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "manifest_version": 1,
                "id": "mock-format@zinc.test",
                "name": "MockDoc Test",
                "version": "1.0.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm", "world": "plugin-format", "language": "rust" },
                "document_format": {
                    "label": "MockDoc",
                    "extensions": ["znmock"],
                    "signatures": [{ "hex": "5A 4E 4D 4F 43 4B 00" }]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        // Not a real component: a document-format plugin must never be instantiated at startup.
        fs::write(dir.join("plugin.wasm"), b"\0asm\x0d\0\x01\0").unwrap();

        let mut host = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(tmp.join("state.json")),
        )
        .expect("discover");
        let formats = host.list_document_formats();
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].plugin_id, "mock-format@zinc.test");
        assert_eq!(formats[0].config.label, "MockDoc");
        assert!(formats[0].cwasm_path.ends_with("mock-format_zinc.test.format.cwasm"));

        let started = host.start_enabled_plugins();
        assert!(started.is_empty(), "{started:?}");
        assert!(!host.is_sandbox_initialized());
        assert!(matches!(host.start_plugin("mock-format@zinc.test"), Ok(WireResult::Ok(_))));
        // Never running is normal for it, not a failed start.
        assert!(host.failed_start_plugin_ids().is_empty());
        assert!(!host.get_plugin("mock-format@zinc.test").unwrap().aot_cached);

        // "Verified" once the reader has compiled it (its own `.format.cwasm`), after the next start.
        fs::create_dir_all(tmp.join("cache")).unwrap();
        fs::write(&formats[0].cwasm_path, b"compiled").unwrap();
        let host_again = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(tmp.join("state.json")),
        )
        .expect("discover again");
        assert!(host_again.get_plugin("mock-format@zinc.test").unwrap().aot_cached);

        host.set_enabled("mock-format@zinc.test", false).unwrap();
        assert!(host.list_document_formats().is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn import_interceptor_stubs_an_import_and_the_trace_records_stubbed_and_built_in_calls() {
        let tmp = temp_test_dir("import-trace");
        let host = PluginHostRuntime::discover_with_options(
            &[],
            tmp.join("cache"),
            Some(tmp.join("state.json")),
        )
        .expect("empty runtime");
        host.set_import_trace(true);
        host.set_import_interceptor(Some(Arc::new(
            |_plugin: &str, iface: &str, func: &str, _args: &[Value]| {
                (iface == "timers" && func == "set-timeout")
                    .then(|| Ok::<Value, ComponentImportError>(json!(41)))
            },
        )));

        // the stub answers set-timeout; log.write is not stubbed and runs the built-in handler
        let stubbed = host.call_host_import(
            "p@x",
            "zinc:plugin/timers@0.1.0",
            "set-timeout",
            &[json!(10)],
        );
        assert_eq!(stubbed.expect("stubbed import"), json!(41));
        host.call_host_import(
            "p@x",
            "zinc:plugin/log@0.1.0",
            "write",
            &[json!("info"), json!("hi")],
        )
        .expect("built-in log.write");

        let trace = host.take_import_trace();
        assert_eq!(trace.len(), 2, "{trace:?}");
        assert_eq!(
            (trace[0].iface.as_str(), trace[0].func.as_str()),
            ("timers", "set-timeout")
        );
        assert_eq!(trace[0].args, vec![json!(10)]);
        assert_eq!(trace[0].result, Ok(json!(41)));
        assert_eq!(
            (trace[1].iface.as_str(), trace[1].func.as_str()),
            ("log", "write")
        );
        assert!(host.take_import_trace().is_empty(), "the list is drained by each take");

        host.set_import_trace(false);
        host.call_host_import(
            "p@x",
            "zinc:plugin/log@0.1.0",
            "write",
            &[json!("info"), json!("again")],
        )
        .expect("built-in log.write");
        assert!(host.take_import_trace().is_empty(), "nothing is recorded while tracing is off");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn discover_defers_wasmtime_sandbox_initialization_until_needed() {
        let tmp = temp_test_dir("discover-lazy");
        let host = PluginHostRuntime::discover_in(
            Some(tmp.join("plugins")),
            Some(tmp.join("old-plugins")),
            tmp.join("cache"),
        );
        assert!(
            !host.is_sandbox_initialized(),
            "PluginHostRuntime::discover() must not eagerly initialize Wasmtime"
        );
        let _ = host.list_plugins();
        let _ = host.contributions();
        assert!(
            !host.is_sandbox_initialized(),
            "Listing manifests and contributions must not initialize Wasmtime"
        );
        // Accessing sandbox() lazily initializes Wasmtime on demand.
        let _engine = host.sandbox();
        assert!(host.is_sandbox_initialized());
    }

    fn runtime_without_plugins(tmp: &Path) -> PluginHostRuntime {
        PluginHostRuntime::discover_with_options(
            &[],
            tmp.join("cache"),
            Some(tmp.join("state.json")),
        )
        .expect("empty runtime")
    }

    #[test]
    fn import_interceptor_stubs_answer_before_the_built_in_handlers() {
        let tmp = temp_test_dir("import-stub");
        let host = runtime_without_plugins(&tmp);
        host.set_import_interceptor(Some(Arc::new(
            |plugin: &str,
             iface: &str,
             func: &str,
             args: &[Value]|
             -> Option<std::result::Result<Value, ComponentImportError>> {
                match (iface, func) {
                    ("timers", "set-timeout") => {
                        Some(Ok(json!({ "plugin": plugin, "ms": args[0].clone() })))
                    }
                    ("library", "count-items") => Some(Err(ComponentImportError::unavailable(
                        "no library in tests",
                    ))),
                    ("shell", "open-external") => {
                        Some(Err(ComponentImportError::Trap("stub trap".to_owned())))
                    }
                    _ => None,
                }
            },
        )));

        // the stub sees the plugin id, the short interface and the kebab-case function, however the caller spelled them
        assert_eq!(
            host.call_host_import(
                "p@x",
                "zinc:plugin/timers@0.1.0",
                "setTimeout",
                &[json!(10)]
            ),
            Ok(json!({ "plugin": "p@x", "ms": 10 }))
        );
        // a stub may answer with a typed error the plugin sees, or with a trap
        assert_eq!(
            host.call_host_import("p@x", "library", "count-items", &[json!({})]),
            Err(ComponentImportError::unavailable("no library in tests"))
        );
        assert_eq!(
            host.call_host_import(
                "p@x",
                "shell",
                "open-external",
                &[json!("https://example.org")]
            ),
            Err(ComponentImportError::Trap("stub trap".to_owned()))
        );
        // `None` lets the built-in handler answer
        let info = host
            .call_host_import("p@x", "app", "get-info", &[])
            .expect("built-in app.get-info");
        assert_eq!(info["name"], json!("Zinc"));

        // removing the interceptor restores the built-in handler for a stubbed import
        host.set_import_interceptor(Some(Arc::new(
            |_plugin: &str,
             iface: &str,
             func: &str,
             _args: &[Value]|
             -> Option<std::result::Result<Value, ComponentImportError>> {
                (iface == "app" && func == "get-info").then(|| Ok(json!("stubbed")))
            },
        )));
        assert_eq!(
            host.call_host_import("p@x", "app", "get-info", &[]),
            Ok(json!("stubbed"))
        );
        host.set_import_interceptor(None);
        let restored = host
            .call_host_import("p@x", "app", "get-info", &[])
            .expect("built-in app.get-info");
        assert_eq!(restored["name"], json!("Zinc"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn import_trace_records_stubbed_and_built_in_calls_in_order_and_clears() {
        let tmp = temp_test_dir("import-trace");
        let host = runtime_without_plugins(&tmp);

        // off by default: nothing is recorded
        host.call_host_import("p@x", "log", "write", &[json!("info"), json!("quiet")])
            .expect("built-in log.write");
        assert!(host.take_import_trace().is_empty());

        host.set_import_trace(true);
        host.set_import_interceptor(Some(Arc::new(
            |_plugin: &str,
             iface: &str,
             func: &str,
             _args: &[Value]|
             -> Option<std::result::Result<Value, ComponentImportError>> {
                match (iface, func) {
                    ("timers", "set-timeout") => Some(Ok(json!(41))),
                    ("library", "count-items") => {
                        Some(Err(ComponentImportError::unavailable("nothing here")))
                    }
                    ("shell", "open-external") => {
                        Some(Err(ComponentImportError::Trap("stub trap".to_owned())))
                    }
                    _ => None,
                }
            },
        )));

        let _ = host.call_host_import("p@x", "timers", "set-timeout", &[json!(10)]);
        let _ = host.call_host_import("p@x", "log", "write", &[json!("info"), json!("hi")]);
        let _ = host.call_host_import("p@x", "library", "count-items", &[json!({})]);
        let _ = host.call_host_import("q@y", "shell", "open-external", &[json!("u")]);

        let trace = host.take_import_trace();
        let order: Vec<(&str, &str, &str)> = trace
            .iter()
            .map(|e| (e.plugin_id.as_str(), e.iface.as_str(), e.func.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![
                ("p@x", "timers", "set-timeout"),
                ("p@x", "log", "write"),
                ("p@x", "library", "count-items"),
                ("q@y", "shell", "open-external"),
            ]
        );
        assert_eq!(trace[0].args, vec![json!(10)]);
        assert_eq!(
            trace[0].result,
            Ok(json!(41)),
            "a stub's answer is recorded"
        );
        assert_eq!(trace[1].args, vec![json!("info"), json!("hi")]);
        assert_eq!(
            trace[1].result,
            Ok(Value::Null),
            "a built-in answer is recorded"
        );
        assert_eq!(
            trace[2].result,
            Err(json!({ "tag": "unavailable", "val": "nothing here" })),
            "a typed error is recorded as its JSON"
        );
        assert_eq!(
            trace[3].result,
            Err(json!("stub trap")),
            "a trap is recorded as its text"
        );

        // taking drains the list, and tracing keeps going
        assert!(host.take_import_trace().is_empty());
        let _ = host.call_host_import("p@x", "timers", "set-timeout", &[json!(1)]);
        assert_eq!(host.take_import_trace().len(), 1);

        // switching tracing off drops what was recorded and stops recording, stubs keep answering
        let _ = host.call_host_import("p@x", "timers", "set-timeout", &[json!(2)]);
        host.set_import_trace(false);
        assert!(host.take_import_trace().is_empty());
        assert_eq!(
            host.call_host_import("p@x", "timers", "set-timeout", &[json!(3)]),
            Ok(json!(41))
        );
        assert!(host.take_import_trace().is_empty());

        // switching it on again starts from an empty list
        host.set_import_trace(true);
        assert!(host.take_import_trace().is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sample_manifests_full_parity_with_bun_aot_schema() {
        let samples_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugin-api/samples");
        if !samples_dir.is_dir() {
            return;
        }
        let tmp = temp_test_dir("samples-parity");
        let host = PluginHostRuntime::discover_with_options(
            &[(samples_dir, true)],
            tmp.join("cache"),
            Some(tmp.join("state.json")),
        )
        .expect("discover sample manifests");

        // All 4 canonical sample plugins from plugin-api/samples/ must load cleanly
        let word_count = host
            .get_plugin("word-count@zinc.example")
            .expect("word-count sample");
        assert_eq!(word_count.world, "plugin");
        assert_eq!(word_count.language.as_deref(), Some("rust"));
        assert_eq!(
            host.get_pref("word-count@zinc.example", "countNumbers"),
            Some(json!(false))
        );
        assert!(!host.has_user_pref("word-count@zinc.example", "countNumbers"));

        let quick_tags = host
            .get_plugin("quick-tags@zinc.example")
            .expect("quick-tags sample");
        assert_eq!(quick_tags.language.as_deref(), Some("js"));
        assert!(quick_tags
            .declared_permissions
            .capabilities
            .contains(&"library.write".to_owned()));

        let highlight_export = host
            .get_plugin("highlight-export@zinc.example")
            .expect("highlight-export sample");
        assert!(highlight_export
            .declared_permissions
            .capabilities
            .contains(&"reader.ui".to_owned()));
        assert!(highlight_export
            .declared_permissions
            .capabilities
            .contains(&"annotations.read".to_owned()));

        let mcp_tools = host
            .get_plugin("mcp-tools@zinc.example")
            .expect("mcp-tools sample");
        assert_eq!(mcp_tools.world, "plugin-mcp");
        assert!(mcp_tools
            .declared_permissions
            .capabilities
            .contains(&"mcp.expose".to_owned()));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn zn_plugin_sup_permissions_and_net_hosts_are_enforced_and_persisted() {
        let tmp = temp_test_dir("perms-enforce");
        // Verify Bun AOT `installed/<id>` directory layout is supported!
        let plugin_dir = tmp.join("installed").join("net-sample@zinc.test");
        fs::create_dir_all(&plugin_dir).unwrap();
        let manifest = json!({
            "manifest_version": 1,
            "id": "net-sample@zinc.test",
            "name": "Net Sample",
            "version": "1.0.0",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-library", "language": "rust" },
            "permissions": {
                "capabilities": ["library.read"],
                "net": { "hosts": ["api.crossref.org", "*.arxiv.org", "http://localhost:11434"] }
            },
            "optional_permissions": {
                "capabilities": ["library.write"]
            }
        });
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let state_file = tmp.join("state.json");
        let mut host = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(state_file.clone()),
        )
        .expect("discover");

        // Nobody has approved this plugin yet: its required permissions wait, nothing is granted.
        assert_eq!(
            host.check_permission("net-sample@zinc.test", "library.read"),
            PermissionState::Denied
        );
        let pending = host
            .get_plugin("net-sample@zinc.test")
            .expect("plugin")
            .pending_approval;
        assert!(!pending.is_empty(), "an unapproved plugin has pending ids");
        let remaining = host
            .approve_pending_plugin_permissions("net-sample@zinc.test", &pending)
            .expect("approve");
        assert!(remaining.is_empty(), "everything pending was approved");

        // Required capability granted, optional is optional, unknown fails closed
        assert_eq!(
            host.check_permission("net-sample@zinc.test", "library.read"),
            PermissionState::Granted
        );
        assert_eq!(
            host.check_permission("net-sample@zinc.test", "library.write"),
            PermissionState::Optional
        );
        assert!(host
            .require_permission("net-sample@zinc.test", "library.read")
            .is_ok());
        assert!(host
            .require_permission("net-sample@zinc.test", "library.write")
            .is_err());
        assert!(host
            .require_permission("net-sample@zinc.test", "not.a.real.cap")
            .is_err());
        assert!(host
            .grant_permission("net-sample@zinc.test", "not.a.real.cap")
            .is_err());

        // Net host checks: exact HTTPS, wildcard subdomain, explicit localhost, blocked foreign & port 23119
        assert!(host
            .check_net_host(
                "net-sample@zinc.test",
                "https://api.crossref.org/works/10.1"
            )
            .is_ok());
        assert!(host
            .check_net_host("net-sample@zinc.test", "https://export.arxiv.org/api/query")
            .is_ok());
        let local_match = host
            .check_net_host(
                "net-sample@zinc.test",
                "http://localhost:11434/api/generate",
            )
            .expect("explicit localhost:11434 allowed");
        assert!(local_match.private_host);
        assert!(host
            .check_net_host("net-sample@zinc.test", "https://evil.example/steal")
            .is_err());
        assert!(host
            .check_net_host("net-sample@zinc.test", "http://127.0.0.1:23119/connector")
            .is_err());

        // Revoke library.read & grant library.write, verify persisted across reload
        host.revoke_permission("net-sample@zinc.test", "library.read")
            .unwrap();
        host.grant_permission("net-sample@zinc.test", "library.write")
            .unwrap();
        assert_eq!(
            host.check_permission("net-sample@zinc.test", "library.read"),
            PermissionState::Denied
        );
        assert_eq!(
            host.check_permission("net-sample@zinc.test", "library.write"),
            PermissionState::Granted
        );

        let reloaded = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(state_file),
        )
        .expect("reload");
        assert_eq!(
            reloaded.check_permission("net-sample@zinc.test", "library.read"),
            PermissionState::Denied
        );
        assert_eq!(
            reloaded.check_permission("net-sample@zinc.test", "library.write"),
            PermissionState::Granted
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn prefs_persistence_validation_type_locking_and_reload() {
        let tmp = temp_test_dir("prefs-persist");
        let plugin_dir = tmp.join("prefs-demo");
        fs::create_dir_all(&plugin_dir).unwrap();
        let manifest = json!({
            "manifest_version": 1,
            "id": "prefs-demo@zinc.test",
            "name": "Prefs Demo",
            "version": "1.0.0",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-core" },
            "default_prefs": {
                "countNumbers": false,
                "maxWords": 500,
                "ui.prefix": "W:"
            }
        });
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let state_file = tmp.join("state.json");
        let mut host = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(state_file.clone()),
        )
        .expect("discover");

        // Type locking against manifest defaults (lifecycle.wit)
        assert!(host
            .set_pref("prefs-demo@zinc.test", "countNumbers", json!("not-a-bool"))
            .is_err());
        assert!(host
            .set_pref("prefs-demo@zinc.test", "bad key with spaces", json!(true))
            .is_err());

        // Atomic set_many_prefs fails all-or-none on invalid entry
        assert!(host
            .set_many_prefs(
                "prefs-demo@zinc.test",
                &[
                    ("countNumbers".to_owned(), json!(true)),
                    ("maxWords".to_owned(), json!("wrong")),
                ],
            )
            .is_err());
        assert_eq!(
            host.get_pref("prefs-demo@zinc.test", "countNumbers"),
            Some(json!(false))
        );

        // Valid write persists to prefs/<id>.json and survives reload
        host.set_many_prefs(
            "prefs-demo@zinc.test",
            &[
                ("countNumbers".to_owned(), json!(true)),
                ("ui.prefix".to_owned(), json!("Words:")),
            ],
        )
        .expect("valid set_many_prefs");
        assert!(host.has_user_pref("prefs-demo@zinc.test", "countNumbers"));
        assert!(!host.has_user_pref("prefs-demo@zinc.test", "maxWords"));

        let prefs_file = tmp.join("prefs").join("prefs-demo@zinc.test.json");
        assert!(
            prefs_file.is_file(),
            "expected per-plugin prefs JSON on disk"
        );
        let raw_disk: Value =
            serde_json::from_str(&fs::read_to_string(&prefs_file).unwrap()).unwrap();
        // Defaults are NEVER written to disk (lifecycle.wit)
        assert!(raw_disk.get("maxWords").is_none());
        assert_eq!(raw_disk["countNumbers"], json!(true));

        let mut reloaded = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(state_file),
        )
        .expect("reload");
        assert_eq!(
            reloaded.get_pref("prefs-demo@zinc.test", "countNumbers"),
            Some(json!(true))
        );
        assert_eq!(
            reloaded.get_pref("prefs-demo@zinc.test", "ui.prefix"),
            Some(json!("Words:"))
        );
        assert_eq!(
            reloaded.get_pref("prefs-demo@zinc.test", "maxWords"),
            Some(json!(500))
        );

        // Clear restores default; reset respects prefix & except
        reloaded
            .clear_pref("prefs-demo@zinc.test", "countNumbers")
            .unwrap();
        assert_eq!(
            reloaded.get_pref("prefs-demo@zinc.test", "countNumbers"),
            Some(json!(false))
        );
        assert!(!reloaded.has_user_pref("prefs-demo@zinc.test", "countNumbers"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_two_part_consent_runtime_registration_and_dispatch() {
        let tmp = temp_test_dir("mcp-dispatch");
        let plugin_dir = tmp.join("mcp-demo");
        fs::create_dir_all(&plugin_dir).unwrap();
        let manifest = json!({
            "manifest_version": 1,
            "id": "mcp-demo@zinc.test",
            "name": "MCP Demo",
            "version": "0.1.0",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-mcp", "language": "js" },
            "permissions": { "capabilities": ["library.read", "mcp.expose"] },
            "mcp": {
                "tools": [
                    {
                        "name": "count_tagged",
                        "description": "Count items with tag",
                        "input_schema": {
                            "type": "object",
                            "properties": { "tag": { "type": "string" } },
                            "required": ["tag"]
                        },
                        "annotations": { "read_only": true, "destructive": false, "idempotent": true }
                    }
                ]
            }
        });
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let state_file = tmp.join("state.json");
        let mut host = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(state_file),
        )
        .expect("discover");

        // Both consents are the user's: approve the required permissions first.
        let pending = host
            .get_plugin("mcp-demo@zinc.test")
            .expect("plugin")
            .pending_approval;
        host.approve_pending_plugin_permissions("mcp-demo@zinc.test", &pending)
            .expect("approve");

        // Exposure switch is OFF by default per mcp.wit
        assert!(!host.is_mcp_exposed("mcp-demo@zinc.test"));
        assert!(host.list_exposed_mcp_tools().is_empty());
        assert!(host
            .invoke_mcp_tool("mcp-demo@zinc.test", "count_tagged", json!({ "tag": "ml" }))
            .unwrap_err()
            .contains("permission-denied(mcp.expose)"));

        // Register runtime tool dynamically
        host.register_mcp_tool(
            "mcp-demo@zinc.test",
            WitMcpToolDef {
                plugin_id: "mcp-demo@zinc.test".to_owned(),
                name: "add_tag".to_owned(),
                description: "Add a tag to an item".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "item": { "type": "string" }, "tag": { "type": "string" } },
                    "required": ["item", "tag"]
                }),
                output_schema: None,
                annotations: PluginMcpToolAnnotations {
                    read_only: false,
                    destructive: false,
                    idempotent: true,
                },
            },
        )
        .expect("runtime MCP tool registration should succeed");

        // Enable exposure switch -> both static and runtime tools appear with `<short>__<name>` prefix
        host.set_mcp_exposed("mcp-demo@zinc.test", true).unwrap();
        let exposed = host.list_exposed_mcp_tools();
        assert_eq!(exposed.len(), 2);
        assert!(exposed.iter().any(|(n, _)| n == "mcp-demo__count_tagged"));
        assert!(exposed.iter().any(|(n, _)| n == "mcp-demo__add_tag"));

        // Missing required argument rejected before invoking WASM
        assert!(host
            .invoke_mcp_tool("mcp-demo@zinc.test", "count_tagged", json!({}))
            .unwrap_err()
            .contains("invalid-argument"));

        // Unregister static tool & revoke mcp.expose
        host.unregister_mcp_tool("mcp-demo@zinc.test", "count_tagged")
            .unwrap();
        assert_eq!(host.list_exposed_mcp_tools().len(), 1);
        host.revoke_permission("mcp-demo@zinc.test", "mcp.expose")
            .unwrap();
        assert!(host.list_exposed_mcp_tools().is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn component_val_json_and_base64_wire_parity_with_zhw() {
        let engine = WasmSandboxEngine::new().unwrap();
        let mut store = engine.new_store().unwrap();

        let rec = Val::Record(vec![
            ("item-key".to_owned(), Val::String("ABCD1234".to_owned())),
            (
                "page-index".to_owned(),
                Val::Option(Some(Box::new(Val::U32(4)))),
            ),
            ("empty-opt".to_owned(), Val::Option(None)),
            ("epoch-ms".to_owned(), Val::U64(1_700_000_000_000)),
            (
                "raw-bytes".to_owned(),
                Val::List(vec![
                    Val::U8(0xde),
                    Val::U8(0xad),
                    Val::U8(0xbe),
                    Val::U8(0xef),
                ]),
            ),
        ]);
        let wire = component_val_to_json(&mut store, &rec, None).expect("Val -> JSON");
        assert_eq!(wire["itemKey"], "ABCD1234");
        assert_eq!(wire["pageIndex"], 4);
        assert!(wire.get("emptyOpt").is_none());
        assert_eq!(wire["epochMs"]["$big"], "1700000000000");
        let b64 = wire["rawBytes"]["$bytes"].as_str().unwrap();
        assert_eq!(base64_decode(b64).unwrap(), vec![0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(
            base64_encode(b"zinc:plugin@0.1.0"),
            "emluYzpwbHVnaW5AMC4xLjA="
        );
        assert_eq!(
            base64_decode("emluYzpwbHVnaW5AMC4xLjA=").unwrap(),
            b"zinc:plugin@0.1.0"
        );
    }

    /// Every data interface is handed to the host bridge, which answers in the WIT's own shapes;
    /// the shapes themselves are tested in `host_bridge`.
    #[test]
    fn imports_reach_the_host_bridge() {
        let tmp = temp_test_dir("bridge-route");
        let host = runtime_without_plugins(&tmp);
        let call = |iface: &str, func: &str, args: &[Value]| {
            host.call_host_import("p@x", iface, func, args)
        };
        assert_eq!(
            call("library", "count-items", &[json!({})]),
            Err(ComponentImportError::permission_denied("library.read"))
        );
        assert_eq!(call("net", "send-many", &[json!([])]), Ok(json!([])));
        assert_eq!(call("secrets", "list-names", &[]), Ok(json!([])));
        assert_eq!(call("l10n", "locale", &[]), Ok(json!("en-US")));
        assert_eq!(
            call("reader", "get-state", &[json!("reader-1")]),
            Err(ComponentImportError::permission_denied("reader.read"))
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    fn build_test_zip(entries: &[(&str, &[u8], u16, &[u8])]) -> Vec<u8> {
        // Each tuple: (name, raw_data, method, payload_bytes)
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, raw, method, payload) in entries {
            let local_offset = out.len() as u32;
            let crc = crc32_ieee(raw);
            let name_bytes = name.as_bytes();
            let comp_len = payload.len() as u32;
            let uncomp_len = raw.len() as u32;

            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&uncomp_len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(payload);

            // Central directory header
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&comp_len.to_le_bytes());
            central.extend_from_slice(&uncomp_len.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);

        // EOCD
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn deflate_stored_block(raw: &[u8]) -> Vec<u8> {
        // RFC 1951 BFINAL=1, BTYPE=00 (stored block inside a valid deflate stream)
        assert!(raw.len() <= u16::MAX as usize);
        let len = raw.len() as u16;
        let nlen = !len;
        let mut out = Vec::with_capacity(5 + raw.len());
        out.push(0x01); // BFINAL=1, BTYPE=00
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(raw);
        out
    }

    #[test]
    fn install_and_uninstall_plugin_from_folder_and_manifest_file() {
        let tmp = temp_test_dir("install-folder");
        let plugins_root = tmp.join("plugins");
        let cache_dir = tmp.join("cache");
        fs::create_dir_all(&plugins_root).unwrap();
        fs::create_dir_all(&cache_dir).unwrap();

        let src_dir = tmp.join("source-plugin");
        fs::create_dir_all(src_dir.join("locales")).unwrap();
        let manifest_v1 = json!({
            "manifest_version": 1,
            "id": "folder-demo@zinc.test",
            "name": "Folder Demo",
            "version": "1.0.0",
            "description": "Demo plugin installed from folder",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin", "language": "rust" },
            "permissions": { "capabilities": ["library.read"] },
            "default_prefs": { "enabledFeature": true }
        });
        fs::write(
            src_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest_v1).unwrap(),
        )
        .unwrap();
        fs::write(src_dir.join("plugin.wasm"), b"\0asm\x01\0\0\0").unwrap();
        fs::write(
            src_dir.join("locales").join("en-US.ftl"),
            "title = Folder Demo\n",
        )
        .unwrap();

        let state_file = plugins_root.join("state.json");
        let mut host = PluginHostRuntime::discover_with_options(
            &[(plugins_root.clone(), false)],
            cache_dir.clone(),
            Some(state_file.clone()),
        )
        .expect("discover empty");
        assert!(host.list_plugins().is_empty());

        // Install from folder
        let summary = host
            .install_plugin_from_path(&src_dir)
            .expect("install from folder");
        assert_eq!(summary.id, "folder-demo@zinc.test");
        assert_eq!(summary.name, "Folder Demo");
        assert_eq!(summary.version, "1.0.0");
        assert!(summary.enabled);
        assert!(summary.plugin_dir.starts_with(&plugins_root));
        assert!(summary.plugin_dir.join("manifest.json").is_file());
        assert!(summary.plugin_dir.join("plugin.wasm").is_file());
        assert!(summary
            .plugin_dir
            .join("locales")
            .join("en-US.ftl")
            .is_file());
        assert_eq!(host.list_plugins().len(), 1);
        assert_eq!(
            host.check_permission("folder-demo@zinc.test", "library.read"),
            PermissionState::Granted
        );

        // Set a user pref and place a synthetic .cwasm file to verify uninstall cleans both
        host.set_pref("folder-demo@zinc.test", "enabledFeature", json!(false))
            .expect("set pref");
        let prefs_file = plugins_root
            .join("prefs")
            .join("folder-demo@zinc.test.json");
        assert!(prefs_file.is_file());
        let cwasm_file = cwasm_path_for(&cache_dir, "folder-demo@zinc.test");
        fs::write(&cwasm_file, b"fake-cwasm").unwrap();
        assert!(cwasm_file.is_file());

        // Upgrade by installing via manifest.json file directly
        let mut manifest_v2 = manifest_v1.clone();
        manifest_v2["version"] = json!("1.1.0");
        fs::write(
            src_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest_v2).unwrap(),
        )
        .unwrap();
        let upgraded = host
            .install_plugin_from_path(&src_dir.join("manifest.json"))
            .expect("upgrade via manifest.json");
        assert_eq!(upgraded.version, "1.1.0");
        assert!(
            !cwasm_file.exists(),
            "upgrade must clear stale .cwasm cache"
        );
        fs::write(&cwasm_file, b"fake-cwasm-v2").unwrap();

        // Uninstall and verify everything is cleanly removed
        let installed_dir = upgraded.plugin_dir.clone();
        let uninstalled_name = host
            .uninstall_plugin("folder-demo@zinc.test")
            .expect("uninstall");
        assert_eq!(uninstalled_name, "Folder Demo");
        assert!(host.list_plugins().is_empty());
        assert!(host.get_plugin("folder-demo@zinc.test").is_none());
        assert!(host.grants("folder-demo@zinc.test").is_none());
        assert!(
            !installed_dir.exists(),
            "installed plugin dir must be deleted"
        );
        assert!(!prefs_file.exists(), "plugin prefs file must be deleted");
        assert!(!cwasm_file.exists(), "plugin .cwasm cache must be deleted");
        assert!(
            src_dir.is_dir(),
            "original source directory must remain untouched"
        );

        // Persisted state.json & grants.json no longer mention the uninstalled plugin
        let saved_state = fs::read_to_string(&state_file).unwrap();
        assert!(!saved_state.contains("folder-demo@zinc.test"));
        let saved_grants = fs::read_to_string(plugins_root.join("grants.json")).unwrap();
        assert!(!saved_grants.contains("folder-demo@zinc.test"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn install_and_uninstall_plugin_from_znplugin_zip_archive() {
        let tmp = temp_test_dir("install-zip");
        let plugins_root = tmp.join("plugins");
        let cache_dir = tmp.join("cache");
        fs::create_dir_all(&plugins_root).unwrap();

        let manifest_bytes = serde_json::to_vec_pretty(&json!({
            "manifest_version": 1,
            "id": "zip-demo@zinc.test",
            "name": "Zip Demo",
            "version": "2.0.0",
            "description": "Packaged in a .znplugin archive",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "dist/plugin.wasm", "world": "plugin-core", "language": "js" },
            "permissions": { "capabilities": ["library.read"] }
        }))
        .unwrap();
        let wasm_bytes = b"\0asm\x01\0\0\0";
        // Include a real fixed-Huffman deflated payload for "hello hello hello!" (RFC 1951 BTYPE=1)
        let deflated_manifest = deflate_stored_block(&manifest_bytes);
        // Also test fixed-Huffman deflate with backreferences via `inflate_raw_deflate`
        let fixed_huffman_abc = [0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00]; // "hello" in RFC 1951 fixed Huffman
        assert_eq!(
            inflate_raw_deflate(&fixed_huffman_abc, 64).unwrap(),
            b"hello"
        );

        let zip_bytes = build_test_zip(&[
            (
                "zip-demo/manifest.json",
                &manifest_bytes,
                8,
                &deflated_manifest,
            ),
            ("zip-demo/dist/plugin.wasm", wasm_bytes, 0, wasm_bytes),
            ("zip-demo/assets/hello.txt", b"hello", 8, &fixed_huffman_abc),
        ]);
        let archive_path = tmp.join("zip-demo.znplugin");
        fs::write(&archive_path, &zip_bytes).unwrap();

        let mut host = PluginHostRuntime::discover_with_options(
            &[(plugins_root.clone(), false)],
            cache_dir,
            Some(plugins_root.join("state.json")),
        )
        .expect("discover");

        let summary = host
            .install_plugin_from_path(&archive_path)
            .expect("install .znplugin");
        assert_eq!(summary.id, "zip-demo@zinc.test");
        assert_eq!(summary.name, "Zip Demo");
        assert!(summary.enabled);
        assert_eq!(
            fs::read_to_string(summary.plugin_dir.join("assets").join("hello.txt")).unwrap(),
            "hello"
        );
        assert!(summary
            .plugin_dir
            .join("dist")
            .join("plugin.wasm")
            .is_file());

        let name = host
            .uninstall_plugin("zip-demo@zinc.test")
            .expect("uninstall");
        assert_eq!(name, "Zip Demo");
        assert!(!summary.plugin_dir.exists());
        assert!(host.list_plugins().is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn install_rejects_invalid_manifest_missing_wasm_and_path_traversal() {
        let tmp = temp_test_dir("install-reject");
        let plugins_root = tmp.join("plugins");
        fs::create_dir_all(&plugins_root).unwrap();

        let mut host = PluginHostRuntime::discover_with_options(
            &[(plugins_root.clone(), false)],
            tmp.join("cache"),
            Some(plugins_root.join("state.json")),
        )
        .expect("discover");

        // 1. Missing .wasm entry
        let no_wasm = tmp.join("missing-wasm");
        fs::create_dir_all(&no_wasm).unwrap();
        fs::write(
            no_wasm.join("manifest.json"),
            serde_json::to_string(&json!({
                "manifest_version": 1,
                "id": "no-wasm@zinc.test",
                "name": "No Wasm",
                "version": "1.0.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm" }
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(host.install_plugin_from_path(&no_wasm).is_err());

        // 2. Path traversal in main.wasm
        let bad_entry = tmp.join("bad-entry");
        fs::create_dir_all(&bad_entry).unwrap();
        fs::write(tmp.join("outside.wasm"), b"\0asm\x01\0\0\0").unwrap();
        fs::write(
            bad_entry.join("manifest.json"),
            serde_json::to_string(&json!({
                "manifest_version": 1,
                "id": "bad-entry@zinc.test",
                "name": "Bad Entry",
                "version": "1.0.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "../outside.wasm" }
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(host.install_plugin_from_path(&bad_entry).is_err());

        // 3. Zip-slip traversal inside .zip
        let evil_zip = build_test_zip(&[("../escape.txt", b"boom", 0, b"boom")]);
        let evil_path = tmp.join("evil.zip");
        fs::write(&evil_path, &evil_zip).unwrap();
        assert!(host.install_plugin_from_path(&evil_path).is_err());

        assert!(host.list_plugins().is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn uninstall_external_dev_plugin_preserves_external_directory() {
        let tmp = temp_test_dir("uninstall-ext");
        let plugins_root = tmp.join("user-plugins");
        let external_root = tmp.join("dev-plugins");
        let ext_plugin = external_root.join("dev-sample");
        fs::create_dir_all(&plugins_root).unwrap();
        fs::create_dir_all(&ext_plugin).unwrap();
        fs::write(
            ext_plugin.join("manifest.json"),
            serde_json::to_string(&json!({
                "manifest_version": 1,
                "id": "dev-sample@zinc.test",
                "name": "Dev Sample",
                "version": "0.1.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm" }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut host = PluginHostRuntime::discover_with_options(
            &[(plugins_root.clone(), false), (external_root.clone(), true)],
            tmp.join("cache"),
            Some(plugins_root.join("state.json")),
        )
        .expect("discover");
        assert!(host.get_plugin("dev-sample@zinc.test").is_some());

        let name = host
            .uninstall_plugin("dev-sample@zinc.test")
            .expect("uninstall external plugin");
        assert_eq!(name, "Dev Sample");
        assert!(host.get_plugin("dev-sample@zinc.test").is_none());
        assert!(
            ext_plugin.join("manifest.json").is_file(),
            "external dev plugin directory must NOT be deleted on uninstall"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn plugin_host_runtime_web_extractor_discovery_priority_skip_and_isolation() {
        use crate::web_extractor::{WebDetectResult, WebExtractorCallError};

        struct ClosureExtractor {
            detect: Box<
                dyn FnMut(&WebExtractInput) -> Result<Option<WebDetectResult>, WebExtractorCallError>
                    + Send
                    + Sync,
            >,
            extract: Box<
                dyn FnMut(&WebExtractInput) -> Result<Vec<WebExtractedItem>, WebExtractorCallError>
                    + Send
                    + Sync,
            >,
        }

        impl WebExtractorHandler for ClosureExtractor {
            fn detect(
                &mut self,
                input: &WebExtractInput,
            ) -> Result<Option<WebDetectResult>, WebExtractorCallError> {
                (self.detect)(input)
            }

            fn extract(
                &mut self,
                input: &WebExtractInput,
            ) -> Result<Vec<WebExtractedItem>, WebExtractorCallError> {
                (self.extract)(input)
            }
        }

        let tmp = temp_test_dir("web-extractor-host");

        // 1. Plain plugin with NO web-extractor export -> must be skipped silently
        let plain_dir = tmp.join("plain-plugin");
        fs::create_dir_all(&plain_dir).unwrap();
        fs::write(
            plain_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "manifest_version": 1,
                "id": "plain-notes@zinc.test",
                "name": "Plain Notes",
                "version": "1.0.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm", "world": "plugin-core", "language": "rust" }
            }))
            .unwrap(),
        )
        .unwrap();

        // 2. High-priority site-specific extractor (Amazon, priority 60) with URL pre-filter
        let amazon_dir = tmp.join("amazon-extractor");
        fs::create_dir_all(&amazon_dir).unwrap();
        fs::write(
            amazon_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "manifest_version": 1,
                "id": "amazon-extractor@zinc.test",
                "name": "Amazon Extractor",
                "version": "1.0.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm", "world": "plugin-extractor", "language": "rust" },
                "activation_events": ["onWebExtract"],
                "web_extractor": {
                    "label": "Amazon Books",
                    "url_patterns": ["^https://(www\\.)?amazon\\.com/"],
                    "priority": 60
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // 3. Multi-item OPAC search extractor (priority 90)
        let opac_dir = tmp.join("opac-extractor");
        fs::create_dir_all(&opac_dir).unwrap();
        fs::write(
            opac_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "manifest_version": 1,
                "id": "opac-extractor@zinc.test",
                "name": "OPAC Search",
                "version": "1.0.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm", "world": "plugin-extractor", "language": "js" },
                "web_extractor": {
                    "label": "Library OPAC",
                    "priority": 90
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // 4. Higher-priority failing extractor (priority 25) to verify error isolation
        let failing_dir = tmp.join("failing-extractor");
        fs::create_dir_all(&failing_dir).unwrap();
        fs::write(
            failing_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "manifest_version": 1,
                "id": "failing-extractor@zinc.test",
                "name": "Failing Scraper",
                "version": "1.0.0",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm", "world": "plugin-extractor", "language": "js" },
                "web_extractor": {
                    "label": "Failing Scraper",
                    "priority": 25
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut host = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(tmp.join("state.json")),
        )
        .expect("discover");

        // None have live components yet -> detect skips all cleanly with 0 errors
        let input_amazon = WebExtractInput::new(
            "https://www.amazon.com/dp/0201633612",
            "<html><title>Design Patterns</title></html>",
        )
        .with_content_type("text/html");
        let empty_detect = host.detect_web_extractors(&input_amazon);
        assert!(empty_detect.matches.is_empty());
        assert!(empty_detect.errors.is_empty());

        // list_web_extractors includes the 3 declared extractors sorted by priority ASC (excludes plain-notes)
        let listed = host.list_web_extractors();
        let ids: Vec<&str> = listed.iter().map(|r| r.plugin_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "failing-extractor@zinc.test",
                "amazon-extractor@zinc.test",
                "opac-extractor@zinc.test",
            ]
        );
        assert!(!host.plugin_has_web_extractor("plain-notes@zinc.test"));

        // Register handlers for the three extractors
        host.register_web_extractor_handler(
            "failing-extractor@zinc.test",
            Box::new(ClosureExtractor {
                detect: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "book".to_owned(),
                        label: None,
                        priority: 25,
                        multi_item: false,
                    }))
                }),
                extract: Box::new(|_| {
                    Err(WebExtractorCallError::Wit {
                        tag: "internal".to_owned(),
                        message: Some("selector broke".to_owned()),
                    })
                }),
            }),
        );
        host.register_web_extractor_handler(
            "amazon-extractor@zinc.test",
            Box::new(ClosureExtractor {
                detect: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "book".to_owned(),
                        label: Some("Amazon Books".to_owned()),
                        priority: 60,
                        multi_item: false,
                    }))
                }),
                extract: Box::new(|_| {
                    Ok(vec![WebExtractedItem {
                        item_json: json!({
                            "itemType": "book",
                            "title": "Design Patterns",
                            "ISBN": "9780201633610"
                        })
                        .to_string(),
                        pdf_urls: vec![],
                        snapshot_title: Some("Amazon Listing".to_owned()),
                    }])
                }),
            }),
        );
        host.register_web_extractor_handler(
            "opac-extractor@zinc.test",
            Box::new(ClosureExtractor {
                detect: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "multiple".to_owned(),
                        label: Some("Library OPAC".to_owned()),
                        priority: 90,
                        multi_item: true,
                    }))
                }),
                extract: Box::new(|_| {
                    Ok(vec![
                        WebExtractedItem {
                            item_json: json!({ "itemType": "book", "title": "Result A" })
                                .to_string(),
                            pdf_urls: vec!["https://opac.example/a.pdf".to_owned()],
                            snapshot_title: None,
                        },
                        WebExtractedItem {
                            item_json: json!({ "itemType": "book", "title": "Result B" })
                                .to_string(),
                            pdf_urls: vec![],
                            snapshot_title: Some("Result B Snapshot".to_owned()),
                        },
                    ])
                }),
            }),
        );

        assert!(host.plugin_has_web_extractor("amazon-extractor@zinc.test"));

        // Amazon URL: failing-extractor (25) fails during extract -> isolated; Amazon (60) succeeds!
        let best = host.extract_web_best(&input_amazon);
        assert_eq!(best.errors.len(), 1);
        assert_eq!(best.errors[0].plugin_id, "failing-extractor@zinc.test");
        assert!(best.errors[0].message.contains("selector broke"));
        let outcome = best.outcome.expect("amazon extractor should succeed");
        assert_eq!(outcome.plugin_id, "amazon-extractor@zinc.test");
        assert_eq!(outcome.items.len(), 1);
        assert_eq!(
            outcome.items[0].parsed_item().unwrap()["title"],
            "Design Patterns"
        );

        // Non-Amazon URL: Amazon skipped via url_patterns; failing fails; OPAC returns 2 items!
        let input_opac = WebExtractInput::new("https://opac.example/search?q=patterns", "<html/>");
        let opac_best = host.extract_web_best(&input_opac);
        let opac_outcome = opac_best.outcome.expect("opac extractor should succeed");
        assert_eq!(opac_outcome.plugin_id, "opac-extractor@zinc.test");
        assert!(opac_outcome.detect.multi_item);
        assert_eq!(opac_outcome.items.len(), 2);
        assert_eq!(opac_outcome.items[0].pdf_urls, vec!["https://opac.example/a.pdf"]);

        // Disabling OPAC removes it from list_web_extractors and extract_web_with_plugin rejects it
        host.set_enabled("opac-extractor@zinc.test", false).unwrap();
        assert!(host
            .extract_web_with_plugin("opac-extractor@zinc.test", &input_opac)
            .unwrap_err()
            .message
            .contains("disabled"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn util_uuid_v4_random_bytes_and_hash_return_real_values() {
        let host = PluginHostRuntime::empty();
        let u1 = host
            .call_host_import("demo@zinc.test", "util", "uuid-v4", &[])
            .expect("uuid-v4");
        let u2 = host
            .call_host_import("demo@zinc.test", "util", "uuid-v4", &[])
            .expect("uuid-v4");
        let s1 = u1.as_str().expect("string uuid");
        let s2 = u2.as_str().expect("string uuid");
        assert_eq!(s1.len(), 36);
        assert_eq!(s1.as_bytes()[14], b'4', "version nibble must be 4: {s1}");
        assert!(
            matches!(s1.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "variant nibble must be RFC 4122: {s1}"
        );
        assert_ne!(s1, s2, "uuid-v4 must generate distinct values");

        let rand_val = host
            .call_host_import("demo@zinc.test", "util", "random-bytes", &[json!(32)])
            .expect("random-bytes");
        let b64 = rand_val["$bytes"].as_str().expect("$bytes base64");
        let bytes = base64_decode(b64).expect("valid base64");
        assert_eq!(bytes.len(), 32);
        assert!(bytes.iter().any(|&b| b != 0), "32 random bytes must not all be zero");

        let too_big = host.call_host_import("demo@zinc.test", "util", "random-bytes", &[json!(65_537)]);
        assert!(matches!(too_big, Err(ComponentImportError::Wit(_))));

        let cmp = host
            .call_host_import(
                "demo@zinc.test",
                "util",
                "semver-compare",
                &[json!("1.2.0"), json!("1.10.0")],
            )
            .expect("semver-compare");
        assert_eq!(cmp, json!(-1));

        let digest = host
            .call_host_import(
                "demo@zinc.test",
                "util",
                "hash",
                &[json!("sha256"), json!({ "$bytes": base64_encode(b"zinc") })],
            )
            .expect("sha256");
        let hash_bytes = base64_decode(digest["$bytes"].as_str().unwrap()).unwrap();
        assert_eq!(hash_bytes.len(), 32);
    }

    #[test]
    fn reader_event_subscription_import_filters_and_replaces_and_requires_permission() {
        let tmp = temp_test_dir("reader-events");
        let id = "reader-event-probe@zinc.test";
        let dir = tmp.join("installed").join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("manifest.json"), json!({
            "manifest_version": 1,
            "id": id,
            "name": "Reader event probe",
            "version": "1.0.0",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-reader", "language": "rust" },
            "permissions": { "capabilities": ["reader.read"] }
        }).to_string()).unwrap();
        let mut host = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)], tmp.join("cache"), Some(tmp.join("state.json")),
        ).expect("discover");
        assert!(host.call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])]).is_err());
        host.grant_permission(id, "reader.read").unwrap();
        host.call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])])
            .expect("subscribe");
        let selection = PluginEvent::ReaderEvent {
            kind: "selection-changed".into(),
            event: json!({"tag":"selection-changed","val":{"reader":"PDF00001","selection":null}}),
        };
        let page = PluginEvent::ReaderEvent {
            kind: "page-changed".into(),
            event: json!({"tag":"page-changed","val":{"reader":"PDF00001","pageIndex":0,"pageLabel":"1"}}),
        };
        let bus = host.event_bus();
        let original = bus.lock().unwrap().deliveries(&selection);
        assert_eq!(original.len(), 1, "real reader.subscribe adds a typed callback");
        assert_eq!(original[0].callback(), "reader-events.on-reader-event");
        assert!(bus.lock().unwrap().deliveries(&page).is_empty());
        host.call_host_import(id, "reader", "subscribe", &[json!(["page-changed"])])
            .expect("replace subscription");
        assert!(bus.lock().unwrap().deliveries(&selection).is_empty());
        assert_eq!(bus.lock().unwrap().deliveries(&page).len(), 1);
        host.call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])])
            .expect("subscribe again");
        host.call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])])
            .expect("replace, not append");
        assert_eq!(bus.lock().unwrap().deliveries(&selection).len(), 1);
        host.call_host_import(id, "reader", "subscribe", &[json!([])])
            .expect("unsubscribe all");
        assert!(bus.lock().unwrap().deliveries(&selection).is_empty());
        host.call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])])
            .expect("subscribe again");
        host.revoke_permission(id, "reader.read").unwrap();
        assert!(host.call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])]).is_err());
        assert!(bus.lock().unwrap().deliveries(&selection).is_empty(), "revocation cancels the subscription");
        // Even a delivery already prepared before revocation must pass the live permission
        // check. Simulate a stale registry entry to exercise both dispatch paths.
        bus.lock().unwrap().subscribe_reader(id, vec!["selection-changed".into()]);
        let reports = host.dispatch_plugin_event(selection.clone());
        assert_eq!(reports.len(), 1);
        assert!(reports[0].skipped_reason().is_some_and(|r| r.contains("reader permission")));
        let shared = Arc::new(Mutex::new(host));
        let reports = PluginHostRuntime::dispatch_event_off_lock(&shared, selection);
        assert_eq!(reports.len(), 1);
        assert!(reports[0].skipped_reason().is_some_and(|r| r.contains("reader permission")));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reader_imports_route_to_plugin_reader_host() {
        let host = PluginHostRuntime::empty();
        if let Ok(mut st) = host.shared_imports.lock() {
            st.grants.insert(
                "reader-demo@zinc.test".to_owned(),
                Grants {
                    capabilities: vec!["reader.read".to_owned(), "reader.control".to_owned()],
                    net_hosts: Vec::new(),
                },
            );
        }
        host.plugin_reader_host()
            .sync_readers(vec![crate::host_reader::ReaderSnapshot::basic(
                "PDF00001",
                "pdf",
                "PDF00001",
                1,
                Some("ITEM0001".to_owned()),
                "Demo.pdf",
                false,
                true,
            )]);

        let readers = host
            .call_host_import("reader-demo@zinc.test", "reader", "list-readers", &[])
            .expect("list-readers");
        assert_eq!(readers.as_array().map(Vec::len), Some(1));
        assert_eq!(readers[0]["id"], "PDF00001");

        // The live component dispatcher reads the shared selection, not a separate cache.
        let reader_host = host.plugin_reader_host();
        let selection = json!({
            "text": "Selected PDF words",
            "draft": {
                "key": null,
                "kind": "highlight",
                "color": "#ffd400",
                "text": "Selected PDF words",
                "comment": null,
                "pageLabel": "1",
                "sortIndex": "00000|000000|00100",
                "position": {
                    "pageIndex": 0, "rects": [[72.0, 600.0, 210.0, 614.0]],
                    "nextPageRects": [], "paths": [], "width": null,
                    "fontSize": null, "rotation": null, "selector": null,
                },
                "tags": [], "authorName": null, "isExternal": false,
            },
        });
        reader_host.update_reader("PDF00001", |r| r.selection = Some(selection.clone()));
        assert_eq!(
            host.call_host_import(
                "reader-demo@zinc.test",
                "reader",
                "get-selection",
                &[json!("PDF00001")]
            )
            .expect("get-selection"),
            selection
        );
        assert!(
            host.call_host_import(
                "ungranted@zinc.test",
                "reader",
                "get-selection",
                &[json!("PDF00001")]
            )
            .is_err()
        );
        host.call_host_import(
            "reader-demo@zinc.test",
            "reader",
            "clear-selection",
            &[json!("PDF00001")],
        )
        .expect("clear-selection");
        assert_eq!(
            host.call_host_import(
                "reader-demo@zinc.test",
                "reader",
                "get-selection",
                &[json!("PDF00001")]
            )
            .expect("get-selection"),
            Value::Null
        );

        host.call_host_import(
            "reader-demo@zinc.test",
            "reader",
            "navigate",
            &[json!("PDF00001"), json!({ "pageIndex": 2 }), json!({ "skipHistory": false })],
        )
        .expect("navigate");
        let state = host
            .call_host_import("reader-demo@zinc.test", "reader", "get-state", &[json!("PDF00001")])
            .expect("get-state");
        assert_eq!(state["primary"]["pageIndex"], 2);
    }

    #[test]
    fn language_pack_plugin_validates_and_rejects_code_or_permissions() {
        let tmp = std::env::temp_dir().join(format!(
            "zinc-lang-pack-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let valid_dir = tmp.join("lang-fr");
        fs::create_dir_all(valid_dir.join("locale/fr")).expect("mkdir");
        fs::write(
            valid_dir.join("manifest.json"),
            r#"{
  "manifest_version": 1,
  "id": "lang-fr@zinc.test",
  "name": "French (Test)",
  "version": "1.0.0",
  "zinc": { "api_version": "0.1" },
  "language_pack": {
    "locale": "fr",
    "native_name": "Français",
    "direction": "ltr",
    "catalog": "locale/fr/ui.json"
  }
}"#,
        )
        .expect("write manifest");
        fs::write(
            valid_dir.join("locale/fr/ui.json"),
            r#"{"locale": "fr", "messages": {"menu.file": "Fichier", "common.cancel": "Annuler"}}"#,
        )
        .expect("write catalog");

        let host = PluginHostRuntime::discover_with_options(
            &[(tmp.clone(), false)],
            tmp.join("cache"),
            Some(tmp.join("state.json")),
        )
        .expect("discover");
        let plugins = host.list_plugins();
        let pack = plugins
            .iter()
            .find(|p| p.id == "lang-fr@zinc.test")
            .expect("language pack should be discovered");
        assert_eq!(pack.world, "language-pack");
        assert!(pack.permissions.is_empty());

        // Reject a language pack that bundles a .wasm file.
        let with_wasm = tmp.join("bad-wasm");
        fs::create_dir_all(with_wasm.join("locale/de")).expect("mkdir");
        fs::write(
            with_wasm.join("manifest.json"),
            r#"{
  "id": "bad-wasm@zinc.test",
  "name": "Bad Pack",
  "version": "1.0.0",
  "language_pack": {
    "locale": "de",
    "native_name": "Deutsch",
    "direction": "ltr",
    "catalog": "locale/de/ui.json"
  }
}"#,
        )
        .expect("write manifest");
        fs::write(with_wasm.join("locale/de/ui.json"), r#"{"menu.file": "Datei"}"#).expect("write");
        fs::write(with_wasm.join("sneaky.wasm"), b"\0asm\x01\0\0\0").expect("write wasm");
        let manifest_raw = fs::read_to_string(with_wasm.join("manifest.json")).expect("read");
        assert!(
            validate_plugin_manifest_json(&manifest_raw, &with_wasm).is_err(),
            "language pack with .wasm must be rejected"
        );

        // Reject a language pack that declares permissions.
        let with_perms = tmp.join("bad-perms");
        fs::create_dir_all(with_perms.join("locale/es")).expect("mkdir");
        fs::write(
            with_perms.join("manifest.json"),
            r#"{
  "id": "bad-perms@zinc.test",
  "name": "Bad Perms",
  "version": "1.0.0",
  "permissions": ["library.read"],
  "language_pack": {
    "locale": "es",
    "native_name": "Español",
    "direction": "ltr",
    "catalog": "locale/es/ui.json"
  }
}"#,
        )
        .expect("write manifest");
        fs::write(with_perms.join("locale/es/ui.json"), r#"{"menu.file": "Archivo"}"#).expect("write");
        let perms_raw = fs::read_to_string(with_perms.join("manifest.json")).expect("read");
        assert!(
            validate_plugin_manifest_json(&perms_raw, &with_perms).is_err(),
            "language pack with permissions must be rejected"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn copied_or_disabled_language_pack_is_not_enabled_and_en_pack_is_rejected() {
        let tmp = std::env::temp_dir().join(format!(
            "zinc-lang-pack-state-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let plugins_root = tmp.join("plugins");
        let cache_dir = tmp.join("cache");
        let state_file = plugins_root.join("state.json");
        fs::create_dir_all(&plugins_root).expect("mkdir");

        // 1. A language pack folder merely copied into `plugins/` (never installed or approved
        //    in `state.json`) MUST stay disabled and MUST NOT be started or registered.
        let copied_dir = plugins_root.join("copied-it");
        fs::create_dir_all(copied_dir.join("locale/it")).expect("mkdir");
        fs::write(
            copied_dir.join("manifest.json"),
            r#"{
  "manifest_version": 1,
  "id": "copied-it@zinc.test",
  "name": "Italian (Copied)",
  "version": "1.0.0",
  "zinc": { "api_version": "0.1" },
  "language_pack": {
    "locale": "it",
    "native_name": "Italiano",
    "catalog": "locale/it/ui.json"
  }
}"#,
        )
        .expect("write manifest");
        fs::write(
            copied_dir.join("locale/it/ui.json"),
            r#"{"locale":"it","messages":{"menu.file":"File IT"}}"#,
        )
        .expect("write catalog");

        let mut host = PluginHostRuntime::discover_with_options(
            &[(plugins_root.clone(), false)],
            cache_dir.clone(),
            Some(state_file.clone()),
        )
        .expect("discover");
        let copied = host
            .get_plugin("copied-it@zinc.test")
            .expect("copied pack discovered");
        assert!(
            !copied.enabled,
            "a language pack folder merely copied into plugins/ must NOT be enabled by default"
        );
        host.start_enabled_plugins();
        assert!(
            !zn_i18n::available_languages(false)
                .iter()
                .any(|l| l.plugin_id.as_deref() == Some("copied-it@zinc.test")),
            "copied unapproved language pack must not be registered"
        );

        // 2. Installer must reject an outside pack claiming `en`, `qps-ploc`, or `qps-rtl`.
        for reserved in ["en", "qps-ploc", "qps-rtl"] {
            let src = tmp.join(format!("bad-{reserved}"));
            fs::create_dir_all(src.join("locale")).expect("mkdir");
            fs::write(
                src.join("manifest.json"),
                format!(
                    r#"{{
  "manifest_version": 1,
  "id": "bad-{reserved}@zinc.test",
  "name": "Bad {reserved}",
  "version": "1.0.0",
  "zinc": {{ "api_version": "0.1" }},
  "language_pack": {{
    "locale": "{reserved}",
    "native_name": "Bad",
    "catalog": "locale/ui.json"
  }}
}}"#
                ),
            )
            .expect("write manifest");
            fs::write(
                src.join("locale/ui.json"),
                r#"{"locale":"en","messages":{"menu.file":"Hijack"}}"#,
            )
            .expect("write catalog");
            let err = host.plan_plugin_install(&src).unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.to_ascii_lowercase().contains(&reserved.to_ascii_lowercase()),
                "rejection reason for '{reserved}' should name the reserved locale, got: {msg}"
            );
        }

        // 3. Installed pack switched OFF stays OFF after restart.
        let src_pt = tmp.join("src-pt");
        fs::create_dir_all(src_pt.join("locale/pt")).expect("mkdir");
        fs::write(
            src_pt.join("manifest.json"),
            r#"{
  "manifest_version": 1,
  "id": "lang-pt@zinc.test",
  "name": "Portuguese (Test)",
  "version": "1.0.0",
  "zinc": { "api_version": "0.1" },
  "language_pack": {
    "locale": "pt",
    "native_name": "Português",
    "catalog": "locale/pt/ui.json"
  }
}"#,
        )
        .expect("write pt manifest");
        fs::write(
            src_pt.join("locale/pt/ui.json"),
            r#"{"locale":"pt","messages":{"menu.file":"Ficheiro"}}"#,
        )
        .expect("write pt catalog");

        host.install_plugin_with_approval(&src_pt, Some(&[]))
            .expect("install pt pack");
        assert!(
            zn_i18n::available_languages(false)
                .iter()
                .any(|l| l.plugin_id.as_deref() == Some("lang-pt@zinc.test"))
        );

        host.set_enabled("lang-pt@zinc.test", false)
            .expect("disable pt pack");
        assert!(
            !zn_i18n::available_languages(false)
                .iter()
                .any(|l| l.plugin_id.as_deref() == Some("lang-pt@zinc.test"))
        );

        // Simulate restart: new PluginHostRuntime reading the same plugins_root & state.json.
        let mut restarted = PluginHostRuntime::discover_with_options(
            &[(plugins_root.clone(), false)],
            cache_dir,
            Some(state_file),
        )
        .expect("discover after restart");
        assert!(
            !restarted
                .get_plugin("lang-pt@zinc.test")
                .expect("pt still installed")
                .enabled
        );
        restarted.start_enabled_plugins();
        assert!(
            !zn_i18n::available_languages(false)
                .iter()
                .any(|l| l.plugin_id.as_deref() == Some("lang-pt@zinc.test")),
            "disabled pack must NOT come back after restart"
        );
        // The prompt/upgrade window helper (`load_enabled_language_packs_from_dir`) follows the
        // exact same `state.json` rule and must load neither the disabled nor the copied pack.
        assert_eq!(load_enabled_language_packs_from_dir(&plugins_root), 0);
        assert!(
            !zn_i18n::available_languages(false)
                .iter()
                .any(|l| l.plugin_id.as_deref() == Some("lang-pt@zinc.test")
                    || l.plugin_id.as_deref() == Some("copied-it@zinc.test"))
        );

        // 4. Oversized manifest.json (> 64 KiB) and oversized catalog (> 512 KiB) are rejected
        //    before reading into memory.
        let big_manifest = tmp.join("big-manifest");
        fs::create_dir_all(big_manifest.join("locale/nl")).expect("mkdir");
        let pad_m = "a".repeat(zn_i18n::MAX_MANIFEST_JSON_BYTES + 128);
        fs::write(
            big_manifest.join("manifest.json"),
            format!("{{\"pad\":\"{pad_m}\"}}"),
        )
        .expect("write big manifest");
        assert!(
            host.plan_plugin_install(&big_manifest).is_err(),
            "oversized manifest.json must be rejected"
        );

        let big_cat = tmp.join("big-catalog");
        fs::create_dir_all(big_cat.join("locale/nl")).expect("mkdir");
        fs::write(
            big_cat.join("manifest.json"),
            r#"{
  "manifest_version": 1,
  "id": "big-nl@zinc.test",
  "name": "Big Dutch",
  "version": "1.0.0",
  "zinc": { "api_version": "0.1" },
  "language_pack": {
    "locale": "nl",
    "native_name": "Nederlands",
    "catalog": "locale/nl/ui.json"
  }
}"#,
        )
        .expect("write manifest");
        let pad_c = "x".repeat(zn_i18n::MAX_PACK_JSON_BYTES + 128);
        fs::write(
            big_cat.join("locale/nl/ui.json"),
            format!("{{\"locale\":\"nl\",\"messages\":{{\"menu.file\":\"{pad_c}\"}}}}"),
        )
        .expect("write big catalog");
        assert!(
            host.plan_plugin_install(&big_cat).is_err(),
            "oversized ui.json catalog must be rejected"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
