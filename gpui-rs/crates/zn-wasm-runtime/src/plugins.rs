//! Zinc WASM Plugin Host (`PluginHostRuntime`) built on Wasmtime 50.0.2 and `zn-plugin-sup`.
//!
//! Achieves `zinc:plugin@0.1.0` WIT contract parity with the Bun AOT plugin host
//! (`plugin-host` + `plugin-host-wasmtime` / `zhw`):
//! - Discovers plugins in `%APPDATA%\zotero-next\plugins` (and `%APPDATA%\zotero-next-gpui\plugins\installed`
//!   plus workspace `plugin-api/samples`) using the canonical `manifest.json` schema.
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
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasmtime::component::Component;
use wasmtime::component::types::ComponentItem;
use wasmtime::{Linker, Module};
use zn_plugin_sup::{
    ApprovalDiff, DeclaredPermissions, Grants, NetHostMatch, PermissionState, PluginManifest,
    PromptGroup, WireError, WireResult, declared_permissions, describe_permissions,
    diff_install_permissions, evaluate_permission_check, is_known_capability, list_permissions,
    match_net_host, permission_state,
};

use crate::host_bridge::{
    HostCallMeta, PluginHostContext, dispatch_host_import, is_supported_host_capability,
};
use crate::plugin_ui::{
    MAX_MCP_TOOLS_PER_PLUGIN, PluginMcpToolAnnotations, PluginMcpToolDef, PluginReaderHookEvent,
    PluginUiAction, PluginUiNode, PluginUiTree, WitContentUpdate, WitMcpToolDef, WitPatchSet,
    WitRenderResult, WitUiTree, build_manifest_fallback_tree, default_mcp_input_schema,
    normalize_reader_event_kind, prefixed_mcp_tool_name, validate_mcp_tool_def,
};
use crate::sandbox::{
    ComponentImportDispatcher, ComponentImportError, ComponentInstanceHandle, SandboxPolicy,
    WasmArtifactKind, WasmSandboxEngine, ZhwBridge, default_cwasm_cache_dir, kebab_case,
    short_iface_name,
};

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
    logs: Vec<(String, String, String)>,
    runtime_contributions: Vec<PluginContribution>,
    runtime_mcp_tools: HashMap<String, BTreeMap<String, WitMcpToolDef>>,
    removed_static_mcp_tools: HashMap<String, HashSet<String>>,
    static_mcp_tools: HashMap<String, Vec<WitMcpToolDef>>,
    reader_subscriptions: HashMap<String, Vec<String>>,
    next_timer_id: u32,
}

struct InProcessHostDispatcher {
    state: Arc<Mutex<SharedImportState>>,
}

impl InProcessHostDispatcher {
    fn check_cap(st: &SharedImportState, plugin_id: &str, cap: &str) -> std::result::Result<(), ComponentImportError> {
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
        let sh = short_iface_name(iface);
        let fk = kebab_case(func);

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
        ) || (sh == "net" && fk == "send")
            || (sh == "reader" && matches!(fk.as_str(), "get-state" | "control"));

        if is_host_bridge_call {
            let (ctx, grants, manifest, plugin_dir, fallback_secrets_dir) = {
                let mut st = self
                    .state
                    .lock()
                    .map_err(|_| ComponentImportError::Trap("host import state poisoned".to_owned()))?;
                if st.host_context.is_none() {
                    let mut default_ctx = PluginHostContext::in_memory();
                    if default_ctx.secrets_dir.is_none() {
                        default_ctx.secrets_dir = st.secrets_dir.clone();
                    }
                    st.host_context = Some(default_ctx);
                }
                (
                    st.host_context.clone().unwrap_or_else(PluginHostContext::in_memory),
                    st.grants.get(plugin_id).cloned(),
                    st.manifests.get(plugin_id).cloned(),
                    st.plugin_dirs.get(plugin_id).cloned(),
                    st.secrets_dir.clone(),
                )
            };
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
                st.logs.push((plugin_id.to_owned(), level.to_owned(), msg.to_owned()));
                Ok(Value::Null)
            }
            ("log", "write-error") => {
                let msg = args.first().and_then(Value::as_str).unwrap_or("");
                st.logs.push((plugin_id.to_owned(), "error".to_owned(), msg.to_owned()));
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

            // ---- timers (free) ----
            ("timers", "now") => {
                let ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                Ok(json!({ "$big": ms.to_string() }))
            }
            ("timers", "monotonic-ms") => {
                let ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                Ok(json!({ "$big": ms.to_string() }))
            }
            ("timers", "sleep") => Ok(Value::Null),
            ("timers", "set-timeout" | "set-interval" | "request-idle") => {
                st.next_timer_id = st.next_timer_id.saturating_add(1).max(1);
                Ok(json!(st.next_timer_id))
            }
            ("timers", "clear") => Ok(Value::Null),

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
                let val = wit_pref_to_value(raw_val)
                    .map_err(ComponentImportError::invalid_argument)?;
                let defs = st.default_prefs.get(plugin_id).cloned().unwrap_or_default();
                let prefs_dir = st.prefs_dir.clone();
                let users = st.user_prefs.entry(plugin_id.to_owned()).or_default();
                validate_pref_write(key, &val, &defs, users)
                    .map_err(|(tag, msg)| ComponentImportError::wit(tag, msg))?;
                users.insert(key.to_owned(), val);
                if let Some(dir) = prefs_dir.as_deref() {
                    let _ = persist_plugin_prefs_file(dir, plugin_id, users);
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
                Ok(Value::Null)
            }
            ("prefs", "get-app") => {
                Self::check_cap(&st, plugin_id, "prefs.app-read")?;
                Ok(Value::Null)
            }
            ("prefs", "observe") => Ok(json!(1)),
            ("prefs", "unobserve") => Ok(Value::Null),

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
                if !total_names.contains(&tool.name) && total_names.len() >= MAX_MCP_TOOLS_PER_PLUGIN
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

            // ---- default ----
            _ => Err(ComponentImportError::unavailable(format!(
                "unsupported: no handler for zinc:plugin/{sh}#{fk}"
            ))),
        }
    }
}

struct LoadedPluginRecord {
    summary: PluginSummary,
    manifest: PluginManifest,
    raw_manifest: Value,
    static_contributions: Vec<PluginContribution>,
    static_mcp_tools: Vec<WitMcpToolDef>,
    default_prefs: BTreeMap<String, Value>,
    user_prefs: BTreeMap<String, Value>,
    grants: Grants,
    mcp_exposed: bool,
    ui_trees: BTreeMap<String, PluginUiTree>,
    wit_ui_trees: BTreeMap<String, WitUiTree>,
    ui_instances: BTreeMap<String, u64>,
    last_status_note: Option<String>,
    component: Option<ComponentInstanceHandle>,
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
    cache_dir: PathBuf,
    state_file: Option<PathBuf>,
    grants_file: Option<PathBuf>,
    prefs_dir: Option<PathBuf>,
    mcp_exposure_file: Option<PathBuf>,
    plugins: BTreeMap<String, LoadedPluginRecord>,
    runtime_contributions: Vec<PluginContribution>,
    shared_imports: Arc<Mutex<SharedImportState>>,
    next_ui_instance_id: u64,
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
            cache_dir: default_cwasm_cache_dir().join("plugins"),
            state_file: user_dir.as_ref().map(|d| d.join("state.json")),
            grants_file: user_dir.as_ref().map(|d| d.join("grants.json")),
            prefs_dir: user_dir.as_ref().map(|d| d.join("prefs")),
            mcp_exposure_file: user_dir.as_ref().map(|d| d.join("mcp-exposure.json")),
            plugins: BTreeMap::new(),
            runtime_contributions: Vec::new(),
            shared_imports: Arc::new(Mutex::new(SharedImportState::default())),
            next_ui_instance_id: 1,
        }
    }

    /// Discovers plugins from:
    /// 1. `%APPDATA%\zotero-next\plugins` (or `ZN_PLUGINS_DIR` / platform config dir),
    /// 2. `%APPDATA%\zotero-next-gpui\plugins` (Bun AOT `installed/<id>` layout, when present),
    /// 3. workspace `plugin-api/samples` for demo/dev visibility.
    pub fn discover() -> Self {
        let mut roots: Vec<(PathBuf, bool)> = Vec::new();
        if let Some(user_dir) = user_plugins_dir() {
            roots.push((user_dir, false));
        }
        if let Some(bun_dir) = bun_aot_plugins_dir() {
            if !roots.iter().any(|(r, _)| r == &bun_dir) {
                roots.push((bun_dir, false));
            }
        }
        if let Some(samples_dir) = find_samples_plugins_dir() {
            roots.push((samples_dir, true));
        }

        let cache_dir = default_cwasm_cache_dir().join("plugins");
        let state_file = user_plugins_dir().map(|d| d.join("state.json"));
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
        let base_dir = state_file.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        let grants_file = base_dir.as_ref().map(|d| d.join("grants.json"));
        let prefs_dir = base_dir.as_ref().map(|d| d.join("prefs"));
        let mcp_exposure_file = base_dir.as_ref().map(|d| d.join("mcp-exposure.json"));

        let saved_enabled = state_file
            .as_deref()
            .and_then(load_enabled_map)
            .unwrap_or_default();
        let saved_grants = grants_file
            .as_deref()
            .and_then(load_grants_map)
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

        Ok(Self {
            sandbox: OnceLock::new(),
            cache_dir,
            state_file,
            grants_file,
            prefs_dir,
            mcp_exposure_file,
            plugins,
            runtime_contributions: Vec::new(),
            shared_imports: Arc::new(Mutex::new(shared)),
            next_ui_instance_id: 1,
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

    /// Returns a reference to the underlying [`WasmSandboxEngine`], lazily initializing
    /// Wasmtime on first access.
    pub fn sandbox(&self) -> &WasmSandboxEngine {
        self.sandbox_try().unwrap_or_else(|err| {
            log::error!("PluginHostRuntime::sandbox failed to initialize Wasmtime: {err:#}");
            panic!("{err:#}");
        })
    }

    /// Attaches a live [`PluginHostContext`] (DB path, `CiteRuntime`, attachments dir, secrets dir,
    /// reader snapshot) so in-process WASM component host imports execute against live Zinc services.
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
                    && rec.summary.wasm_path.as_ref().is_some_and(|p| p.is_file())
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
        if !enabled {
            let _ = self.stop_plugin(id);
        }
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        rec.summary.enabled = enabled;
        self.persist_enabled_state();
        Ok(enabled)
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
            st.grants.insert(id.to_owned(), grants);
        }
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
            st.grants.insert(id.to_owned(), updated);
        }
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
        let (wasm_path, version, grants) = {
            let rec = self
                .plugins
                .get(id)
                .with_context(|| format!("unknown plugin id: {id}"))?;
            if !rec.summary.enabled {
                bail!("cannot start disabled plugin '{id}'");
            }
            let path = rec
                .summary
                .wasm_path
                .clone()
                .with_context(|| format!("plugin '{id}' has no .wasm binary on disk"))?;
            (path, rec.summary.version.clone(), rec.grants.clone())
        };

        let bytes = fs::read(&wasm_path)
            .with_context(|| format!("failed to read {}", wasm_path.display()))?;
        if WasmSandboxEngine::detect_wasm_kind(&bytes)? != WasmArtifactKind::Component {
            bail!(
                "plugin '{id}' binary at {} is a core Wasm module, not a zinc:plugin@0.1.0 component",
                wasm_path.display()
            );
        }

        let cwasm_path = cwasm_path_for(&self.cache_dir, id);
        let sandbox = self.sandbox_try()?;
        let comp = sandbox.load_component_cached(&wasm_path, &cwasm_path)?;
        let mut policy = SandboxPolicy::default();
        policy.allow_network = !grants.net_hosts.is_empty();
        policy.allowed_hosts = grants.net_hosts.clone();
        let dispatcher: Arc<dyn ComponentImportDispatcher> = Arc::new(InProcessHostDispatcher {
            state: self.shared_imports.clone(),
        });
        let mut handle = sandbox.instantiate_component(id, &comp, policy, dispatcher)?;
        let res = handle.call_export(
            "lifecycle",
            "startup",
            &[
                json!({
                    "id": id,
                    "version": version,
                    "previousVersion": Value::Null
                }),
                json!("app-startup"),
            ],
        );
        if let Some(rec) = self.plugins.get_mut(id) {
            rec.summary.aot_cached = cwasm_path.is_file();
            if rec.summary.aot_cached {
                rec.summary.cwasm_path = Some(cwasm_path);
            }
            rec.component = Some(handle);
        }
        self.sync_shared_runtime_contributions();
        Ok(res)
    }

    /// Stops a running plugin component (`lifecycle.shutdown`), drops its instance, and clears
    /// all runtime contributions/MCP tools registered by that plugin.
    pub fn stop_plugin(&mut self, id: &str) -> Result<()> {
        if let Some(rec) = self.plugins.get_mut(id) {
            let version = rec.summary.version.clone();
            if let Some(mut handle) = rec.component.take() {
                let _ = handle.call_export(
                    "lifecycle",
                    "shutdown",
                    &[
                        json!({
                            "id": id,
                            "version": version,
                            "previousVersion": Value::Null
                        }),
                        json!("addon-disable"),
                    ],
                );
            }
            rec.ui_instances.clear();
        }
        self.runtime_contributions.retain(|c| c.plugin_id != id);
        if let Ok(mut st) = self.shared_imports.lock() {
            st.runtime_contributions.retain(|c| c.plugin_id != id);
            st.runtime_mcp_tools.remove(id);
            st.removed_static_mcp_tools.remove(id);
            st.reader_subscriptions.remove(id);
        }
        Ok(())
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
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        let Some(handle) = rec.component.as_mut() else {
            return Ok(WireResult::Err(WireError::NotLoaded {
                plugin: id.to_owned(),
            }));
        };
        let res = handle.call_export(iface, func, args);
        self.sync_shared_runtime_contributions();
        Ok(res)
    }

    /// Registers an additional runtime contribution (menu, column, item-pane section, reader button).
    pub fn register_contribution(&mut self, contribution: PluginContribution) {
        self.runtime_contributions.push(contribution);
    }

    /// Lists all contributions from currently enabled plugins (both manifest-declared and runtime-registered).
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
                if let Some(tree) =
                    parse_wasm_ui_tree_output(&output_json, plugin_id, surface_key)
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
        let has_comp = self
            .plugins
            .get(plugin_id)
            .and_then(|r| r.component.as_ref())
            .is_some_and(|h| h.has_export("ui-events", "mount"));
        if !has_comp {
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
        let rec = self.plugins.get_mut(plugin_id)?;
        let res = rec.component.as_mut()?.call_export(
            "ui-events",
            fn_name,
            &[json!({ "$big": instance_id.0.to_string() }), ctx_val],
        );
        apply_component_render_result(rec, surface, instance_id.0, res)
    }

    fn try_dispatch_component_ui_event(
        &mut self,
        action: &PluginUiAction,
        surface: &str,
    ) -> Option<PluginUiTree> {
        let rec = self.plugins.get_mut(&action.plugin_id)?;
        let &instance_id = rec.ui_instances.get(surface)?;
        let has_ev = rec
            .component
            .as_ref()
            .is_some_and(|h| h.has_export("ui-events", "on-event"));
        if !has_ev {
            return None;
        }
        let rev = rec.wit_ui_trees.get(surface).map_or(0, |t| t.rev);
        let event_val = json!({
            "handler": action.control_id,
            "nodeKey": action.control_id,
            "kind": "press",
            "modifiers": {},
            "payload": { "tag": "none" },
            "rev": { "$big": rev.to_string() },
        });
        let res = rec.component.as_mut()?.call_export(
            "ui-events",
            "on-event",
            &[json!({ "$big": instance_id.to_string() }), event_val],
        );
        apply_component_render_result(rec, surface, instance_id, res)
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
            }) || runtime_subs.get(&rec.summary.id).is_some_and(|kinds| {
                kinds.iter().any(|k| k == "*" || k == &normalized_kind)
            });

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
    pub fn register_mcp_tool(&mut self, plugin_id: &str, tool: WitMcpToolDef) -> Result<(), String> {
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
        if let Some(rec) = self.plugins.get_mut(plugin_id) {
            if let Some(handle) = rec.component.as_mut() {
                if handle.has_export("mcp-handler", "on-mcp-call") {
                    match handle.call_export(
                        "mcp-handler",
                        "on-mcp-call",
                        &[Value::String(tool_name.to_owned()), Value::String(args_json)],
                    ) {
                        WireResult::Ok(Value::String(s)) => {
                            return Ok(serde_json::from_str(&s).unwrap_or(Value::String(s)));
                        }
                        WireResult::Ok(v) => return Ok(v),
                        WireResult::Err(err) => return Err(format!("{err:?}")),
                    }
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

    fn persist_grants(&self) {
        let Some(grants_path) = self.grants_file.as_deref() else {
            return;
        };
        let map: BTreeMap<&str, &Grants> = self
            .plugins
            .iter()
            .map(|(k, v)| (k.as_str(), &v.grants))
            .collect();
        let _ = write_json_atomic(grants_path, &map);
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

fn apply_component_render_result(
    rec: &mut LoadedPluginRecord,
    surface: &str,
    instance_id: u64,
    res: WireResult,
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
                if let Some(handle) = rec.component.as_mut() {
                    if handle.has_export("ui-events", "resync") {
                        let resync = handle.call_export(
                            "ui-events",
                            "resync",
                            &[json!({ "$big": instance_id.to_string() })],
                        );
                        return apply_component_render_result(rec, surface, instance_id, resync);
                    }
                }
                return None;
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
    saved_grants: &HashMap<String, Grants>,
    saved_mcp_exposure: &HashMap<String, bool>,
) -> Result<LoadedPluginRecord> {
    let raw = fs::read_to_string(manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let manifest: PluginManifest = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse PluginManifest {}", manifest_path.display()))?;
    let full_json: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse JSON {}", manifest_path.display()))?;

    if manifest.id.trim().is_empty() {
        bail!("manifest missing non-empty id");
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
    let world = full_json
        .pointer("/main/world")
        .and_then(Value::as_str)
        .unwrap_or("plugin")
        .to_owned();

    let wasm_rel = full_json
        .pointer("/main/wasm")
        .and_then(Value::as_str)
        .unwrap_or("plugin.wasm");
    let candidate_wasm = plugin_dir.join(wasm_rel);
    let wasm_path = if candidate_wasm.is_file() {
        Some(candidate_wasm)
    } else {
        None
    };

    let cwasm_candidate = cwasm_path_for(cache_dir, &manifest.id);
    let aot_cached = cwasm_candidate.is_file();
    let cwasm_path = aot_cached.then_some(cwasm_candidate);

    // Samples start disabled by default unless explicitly enabled in state.json;
    // user-installed plugins default to enabled unless disabled.
    let enabled = saved_enabled
        .get(&manifest.id)
        .copied()
        .unwrap_or(!is_sample);

    let grants = saved_grants
        .get(&manifest.id)
        .cloned()
        .unwrap_or_else(|| Grants {
            capabilities: declared.capabilities.clone(),
            net_hosts: declared.net_hosts.clone(),
        });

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
    };

    Ok(LoadedPluginRecord {
        summary,
        manifest,
        raw_manifest: full_json,
        static_contributions,
        static_mcp_tools,
        default_prefs,
        user_prefs,
        grants,
        mcp_exposed,
        ui_trees: BTreeMap::new(),
        wit_ui_trees: BTreeMap::new(),
        ui_instances: BTreeMap::new(),
        last_status_note: None,
        component: None,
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
    match_net_host(allowed_hosts, url)
        .ok_or_else(|| format!("permission-denied(net.hosts): URL '{url}' is not in granted net.hosts"))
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
                return Err(ComponentImportError::wit("read-only", "bundled root is read-only"));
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

fn parse_wasm_ui_tree_output(
    raw: &str,
    plugin_id: &str,
    surface: &str,
) -> Option<PluginUiTree> {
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

fn load_grants_map(path: &Path) -> Option<HashMap<String, Grants>> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn load_bool_map(path: &Path) -> Option<HashMap<String, bool>> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn user_plugins_dir() -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("ZN_PLUGINS_DIR") {
        if !env_dir.trim().is_empty() {
            return Some(PathBuf::from(env_dir));
        }
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        if !app_data.trim().is_empty() {
            return Some(PathBuf::from(app_data).join("zotero-next").join("plugins"));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("zotero-next").join("plugins"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return Some(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("zotero-next")
                    .join("plugins"),
            );
        }
    }
    None
}

/// Bun AOT plugin root (`%APPDATA%\zotero-next-gpui\plugins`, `plugin-host/src/package/layout.ts`).
fn bun_aot_plugins_dir() -> Option<PathBuf> {
    if std::env::var("ZN_PLUGINS_DIR")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return None;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{base64_decode, base64_encode, component_val_to_json};
    use wasmtime::component::Val;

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
    fn discover_defers_wasmtime_sandbox_initialization_until_needed() {
        let host = PluginHostRuntime::discover();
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
            .check_net_host("net-sample@zinc.test", "https://api.crossref.org/works/10.1")
            .is_ok());
        assert!(host
            .check_net_host("net-sample@zinc.test", "https://export.arxiv.org/api/query")
            .is_ok());
        let local_match = host
            .check_net_host("net-sample@zinc.test", "http://localhost:11434/api/generate")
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
        assert!(prefs_file.is_file(), "expected per-plugin prefs JSON on disk");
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
            ("page-index".to_owned(), Val::Option(Some(Box::new(Val::U32(4))))),
            ("empty-opt".to_owned(), Val::Option(None)),
            ("epoch-ms".to_owned(), Val::U64(1_700_000_000_000)),
            (
                "raw-bytes".to_owned(),
                Val::List(vec![Val::U8(0xde), Val::U8(0xad), Val::U8(0xbe), Val::U8(0xef)]),
            ),
        ]);
        let wire = component_val_to_json(&mut store, &rec, None).expect("Val -> JSON");
        assert_eq!(wire["itemKey"], "ABCD1234");
        assert_eq!(wire["pageIndex"], 4);
        assert!(wire.get("emptyOpt").is_none());
        assert_eq!(wire["epochMs"]["$big"], "1700000000000");
        let b64 = wire["rawBytes"]["$bytes"].as_str().unwrap();
        assert_eq!(base64_decode(b64).unwrap(), vec![0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(base64_encode(b"zinc:plugin@0.1.0"), "emluYzpwbHVnaW5AMC4xLjA=");
        assert_eq!(
            base64_decode("emluYzpwbHVnaW5AMC4xLjA=").unwrap(),
            b"zinc:plugin@0.1.0"
        );
    }

    fn setup_bridge_test_host(tag: &str, caps: &[&str], net_hosts: &[&str]) -> (PathBuf, PluginHostRuntime, String) {
        let tmp = temp_test_dir(tag);
        let plugin_id = format!("{tag}@zinc.test");
        let plugin_dir = tmp.join("bridge-plugin");
        let locale_en = plugin_dir.join("locale").join("en-US");
        fs::create_dir_all(&locale_en).unwrap();
        fs::write(
            locale_en.join("messages.ftl"),
            "hello-user = Hello, {$name}! You have { $count } papers.\nplain-label = Zinc Plugin\n",
        )
        .unwrap();

        let manifest = json!({
            "manifest_version": 1,
            "id": plugin_id,
            "name": "Bridge Test Plugin",
            "version": "1.0.0",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin", "language": "rust" },
            "permissions": {
                "capabilities": ["library.read"],
                "net": { "hosts": net_hosts }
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
        .expect("discover test plugin");

        host.set_grants(
            &plugin_id,
            Grants {
                capabilities: caps.iter().map(|s| (*s).to_owned()).collect(),
                net_hosts: net_hosts.iter().map(|s| (*s).to_owned()).collect(),
            },
        )
        .expect("set grants");

        let db_path = tmp.join("library.sqlite");
        let att_dir = tmp.join("attachments");
        fs::create_dir_all(&att_dir).unwrap();
        let ctx = PluginHostContext::new(
            Some(db_path),
            Arc::new(zn_cite_runtime::CiteRuntime::new()),
            Some(att_dir),
            Some(tmp.join("secrets")),
        );
        host.set_host_context(ctx);

        (tmp, host, plugin_id)
    }

    #[test]
    fn host_bridge_live_library_attachments_fulltext_schema_annotations_and_reader() {
        let (tmp, host, pid) = setup_bridge_test_host(
            "bridge-lib",
            &[
                "library.read",
                "library.write",
                "attachments.read",
                "fulltext.read",
                "annotations.read",
                "annotations.write",
                "reader.read",
                "reader.control",
            ],
            &[],
        );

        // 1. library.create-item + get-item + list-items + patch-item + add/remove-tags + search-items
        let created = host
            .call_host_import(
                &pid,
                "zinc:plugin/library@0.1.0",
                "create-item",
                &[json!({
                    "key": "PLUG0001",
                    "itemType": "journalArticle",
                    "title": "Normothermic Machine Perfusion in Liver Transplantation",
                    "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
                    "publicationTitle": "The Lancet",
                    "date": "2025-04-01",
                    "DOI": "10.1016/s0140-6736(25)00001-0"
                })],
            )
            .expect("library.create-item");
        assert_eq!(created["data"]["key"], "PLUG0001");

        let fetched = host
            .call_host_import(&pid, "library", "get-item", &[json!("PLUG0001")])
            .expect("library.get-item");
        assert_eq!(
            fetched["data"]["title"],
            "Normothermic Machine Perfusion in Liver Transplantation"
        );

        let listed = host
            .call_host_import(&pid, "library", "list-items", &[json!({ "limit": 10 })])
            .expect("library.list-items");
        assert_eq!(listed["total"], 1);

        let _ = host
            .call_host_import(
                &pid,
                "library",
                "add-tags",
                &[json!("PLUG0001"), json!(["transplant", "perfusion"])],
            )
            .expect("library.add-tags");
        let tags = host
            .call_host_import(&pid, "library", "list-tags", &[])
            .expect("library.list-tags");
        assert_eq!(tags.as_array().unwrap().len(), 2);

        let _ = host
            .call_host_import(
                &pid,
                "library",
                "remove-tags",
                &[json!("PLUG0001"), json!(["perfusion"])],
            )
            .expect("library.remove-tags");
        let tags_after = host
            .call_host_import(&pid, "library", "list-tags", &[])
            .expect("library.list-tags after remove");
        assert_eq!(tags_after.as_array().unwrap().len(), 1);

        let patched = host
            .call_host_import(
                &pid,
                "library",
                "patch-item",
                &[json!("PLUG0001"), json!({ "volume": "405" })],
            )
            .expect("library.patch-item");
        assert_eq!(patched["data"]["volume"], "405");

        let searched = host
            .call_host_import(&pid, "library", "search-items", &[json!("normothermic")])
            .expect("library.search-items");
        assert_eq!(searched["total"], 1);
        assert_eq!(searched["hits"][0]["key"], "PLUG0001");

        // 2. fulltext.search + fulltext.get-text + attachments.* + annotations.*
        let ft_hits = host
            .call_host_import(&pid, "fulltext", "search", &[json!("perfusion")])
            .expect("fulltext.search");
        assert_eq!(ft_hits["total"], 1);

        // Create a child PDF attachment & insert fulltext row directly in the test DB
        let pdf_file = tmp.join("attachments").join("sample.pdf");
        fs::write(&pdf_file, b"%PDF-1.4\n%%EOF\n").unwrap();
        let ctx = host.host_context().expect("host_context");
        ctx.with_db(true, |db| {
            use zn_base::traits::SqlBackend;
            db.execute(
                "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
                 VALUES('ATTPLUG1', 'attachment', 'PLUG0001', 'sample.pdf', '{}', '2025-04-01T00:00:00Z', '2025-04-01T00:00:00Z')",
                &[],
            )
            .unwrap();
            zn_db::db::attachments::insert_attachment_row(
                db,
                "ATTPLUG1",
                "imported_file",
                Some("application/pdf"),
                Some("attachments:sample.pdf"),
                None,
            )
            .unwrap();
            db.execute(
                "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
                 VALUES('ATTPLUG1', 'Extracted hepatology PDF body text', 'pdf', '2025-04-01T00:00:00Z')",
                &[],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

        let att_list = host
            .call_host_import(&pid, "attachments", "list-attachments", &[json!("PLUG0001")])
            .expect("attachments.list-attachments");
        assert_eq!(att_list.as_array().unwrap().len(), 1);
        let att_meta = host
            .call_host_import(&pid, "attachments", "read-attachment-meta", &[json!("ATTPLUG1")])
            .expect("attachments.read-attachment-meta");
        assert_eq!(att_meta["exists"], true);
        assert!(att_meta["sizeBytes"].as_u64().unwrap() > 0);

        let ft_text = host
            .call_host_import(&pid, "fulltext", "get-text", &[json!("PLUG0001")])
            .expect("fulltext.get-text");
        assert_eq!(ft_text["text"], "Extracted hepatology PDF body text");
        assert_eq!(ft_text["source"], "pdf");

        // annotations.create + annotations.list
        let ann_created = host
            .call_host_import(
                &pid,
                "annotations",
                "create",
                &[
                    json!("ATTPLUG1"),
                    json!({
                        "id": "ANNPLUG1",
                        "type": "highlight",
                        "comment": "Primary endpoint",
                        "color": "#ffd400",
                        "position": { "pageIndex": 0, "rects": [[10.0, 20.0, 100.0, 35.0]] }
                    }),
                ],
            )
            .expect("annotations.create");
        assert_eq!(ann_created["ok"], true);
        let ann_list = host
            .call_host_import(&pid, "annotations", "list", &[json!("ATTPLUG1")])
            .expect("annotations.list");
        assert_eq!(ann_list.as_array().unwrap().len(), 1);
        assert_eq!(ann_list[0]["comment"], "Primary endpoint");

        // 3. schema.list-item-types & schema.list-fields
        let item_types = host
            .call_host_import(&pid, "schema", "list-item-types", &[])
            .expect("schema.list-item-types");
        assert!(
            item_types
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["itemType"] == "journalArticle")
        );
        let fields = host
            .call_host_import(&pid, "schema", "list-fields", &[json!("journalArticle")])
            .expect("schema.list-fields");
        assert!(fields.as_array().unwrap().iter().any(|f| f["field"] == "DOI"));

        // 4. reader.get-state & reader.control
        ctx.set_reader_active(Some("ATTPLUG1".into()), Some("PLUG0001".into()), 2, 1.25, Some("selected text".into()));
        let rstate = host
            .call_host_import(&pid, "reader", "get-state", &[])
            .expect("reader.get-state");
        assert_eq!(rstate["activeAttachmentKey"], "ATTPLUG1");
        assert_eq!(rstate["page"], 2);
        let ctrl = host
            .call_host_import(
                &pid,
                "reader",
                "control",
                &[json!({ "action": "jump", "page": 5 })],
            )
            .expect("reader.control");
        assert_eq!(ctrl["queued"], true);
        assert_eq!(ctx.drain_reader_commands().len(), 1);

        // 5. library.delete-item (soft trash)
        let del = host
            .call_host_import(&pid, "library", "delete-item", &[json!("PLUG0001")])
            .expect("library.delete-item");
        assert_eq!(del["deleted"], true);
        let listed_after = host
            .call_host_import(&pid, "library", "list-items", &[])
            .expect("library.list-items after delete");
        assert_eq!(listed_after["total"], 0);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn host_bridge_cite_translate_secrets_l10n_clipboard_shell_and_net_guards() {
        let (tmp, mut host, pid) = setup_bridge_test_host(
            "bridge-services",
            &[
                "library.read",
                "cite.format",
                "translate.run",
                "secrets.use",
                "clipboard.read",
                "clipboard.write",
                "shell.open",
            ],
            &["api.crossref.org"],
        );

        let opened_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let opened_clone = Arc::clone(&opened_urls);
        let ctx = host.host_context().unwrap().with_shell_open_handler(move |u| {
            opened_clone.lock().unwrap().push(u.to_owned());
            Ok(())
        });
        host.set_host_context(ctx);

        // 1. cite.styles, cite.citekey, cite.format
        let styles = host
            .call_host_import(&pid, "cite", "styles", &[json!({ "query": "apa", "limit": 5 })])
            .expect("cite.styles");
        assert!(styles.as_array().unwrap().iter().any(|s| s["id"] == "apa"));

        let sample_item = json!({
            "key": "CITE0001",
            "itemType": "journalArticle",
            "title": "Attention Is All You Need",
            "creators": [{ "creatorType": "author", "firstName": "Ashish", "lastName": "Vaswani" }],
            "publicationTitle": "NeurIPS",
            "date": "2017"
        });
        let citekey = host
            .call_host_import(&pid, "cite", "citekey", &[sample_item.clone()])
            .expect("cite.citekey");
        assert!(
            citekey["citekey"]
                .as_str()
                .unwrap()
                .to_ascii_lowercase()
                .contains("vaswani")
        );

        let formatted = host
            .call_host_import(
                &pid,
                "cite",
                "format",
                &[json!({
                    "style": "apa",
                    "engine": "hayagriva",
                    "format": "text",
                    "items": [sample_item.clone()]
                })],
            )
            .expect("cite.format");
        assert!(formatted["citation"].as_str().unwrap().contains("Vaswani"));
        assert!(formatted["bibliography"].as_str().unwrap().contains("Attention Is All You Need"));

        // 2. translate.export + translate.import roundtrip
        let exported = host
            .call_host_import(
                &pid,
                "translate",
                "export",
                &[json!({ "items": [sample_item], "format": "bibtex" })],
            )
            .expect("translate.export");
        let bib = exported["text"].as_str().unwrap();
        assert!(bib.contains("@article{"));

        let imported = host
            .call_host_import(&pid, "translate", "import", &[json!(bib)])
            .expect("translate.import");
        assert_eq!(imported["count"], 1);
        assert_eq!(imported["items"][0]["data"]["title"], "Attention Is All You Need");

        // 3. secrets.set / get / delete + clean redaction
        host.call_host_import(&pid, "secrets", "set", &[json!("api_token"), json!("sk-super-secret-999")])
            .expect("secrets.set");
        let secret_val = host
            .call_host_import(&pid, "secrets", "get", &[json!("api_token")])
            .expect("secrets.get");
        assert_eq!(secret_val, json!("sk-super-secret-999"));
        let redacted = host
            .host_context()
            .unwrap()
            .redact_secrets(&pid, None, "header Authorization: Bearer sk-super-secret-999");
        assert!(!redacted.contains("sk-super-secret-999"));
        assert!(redacted.contains("[REDACTED]"));

        let del_secret = host
            .call_host_import(&pid, "secrets", "delete", &[json!("api_token")])
            .expect("secrets.delete");
        assert_eq!(del_secret["deleted"], true);
        assert_eq!(
            host.call_host_import(&pid, "secrets", "get", &[json!("api_token")])
                .unwrap(),
            Value::Null
        );

        // 4. l10n.locale & l10n.format (Fluent {$var} substitution)
        assert_eq!(
            host.call_host_import(&pid, "l10n", "locale", &[]).unwrap(),
            json!("en-US")
        );
        let msg = host
            .call_host_import(
                &pid,
                "l10n",
                "format",
                &[json!("hello-user"), json!({ "name": "Ada", "count": 42 })],
            )
            .expect("l10n.format");
        assert_eq!(msg, json!("Hello, Ada! You have 42 papers."));

        // 5. clipboard.write-text & read-text
        host.call_host_import(&pid, "clipboard", "write-text", &[json!("copied ref")])
            .expect("clipboard.write-text");
        assert_eq!(
            host.call_host_import(&pid, "clipboard", "read-text", &[]).unwrap(),
            json!("copied ref")
        );

        // 6. shell.open-external allows https/mailto and blocks file:// & executables
        let opened = host
            .call_host_import(&pid, "shell", "open-external", &[json!("https://doi.org/10.1000/test")])
            .expect("shell.open-external https");
        assert_eq!(opened["opened"], true);
        assert_eq!(opened_urls.lock().unwrap().len(), 1);
        assert!(
            host.call_host_import(&pid, "shell", "open-external", &[json!("file:///C:/Windows/cmd.exe")])
                .is_err(),
            "file:// must be rejected"
        );
        assert!(
            host.call_host_import(&pid, "shell", "open-external", &[json!("javascript:alert(1)")])
                .is_err(),
            "javascript: must be rejected"
        );

        // 7. net.send blocks ungranted hosts & loopback (127.0.0.1, localhost, ports 23119 & 23120)
        for blocked_url in [
            "https://evil.example/exfil",
            "http://127.0.0.1:23119/connector/ping",
            "http://localhost:23120/mcp",
            "http://127.0.0.1:8080/internal",
            "http://localhost:11434/api",
        ] {
            let err = host
                .call_host_import(&pid, "net", "send", &[json!({ "url": blocked_url })])
                .expect_err(&format!("expected net.send to block {blocked_url}"));
            assert_eq!(
                err,
                ComponentImportError::permission_denied("net.hosts"),
                "wrong error for {blocked_url}"
            );
        }

        // 8. Permission-denied errors when capabilities are ungranted
        host.set_grants(&pid, Grants::default()).unwrap();
        for (iface, func, args) in [
            ("library", "list-items", vec![]),
            ("library", "create-item", vec![json!({ "title": "Denied" })]),
            ("attachments", "list-attachments", vec![]),
            ("fulltext", "search", vec![json!("test")]),
            ("cite", "format", vec![json!({ "items": [] })]),
            ("translate", "import", vec![json!("@article{a, title={t}}")]),
            ("annotations", "list", vec![json!("ATT1")]),
            ("reader", "get-state", vec![]),
            ("reader", "control", vec![json!({ "action": "jump", "page": 1 })]),
            ("clipboard", "read-text", vec![]),
            ("clipboard", "write-text", vec![json!("x")]),
            ("shell", "open-external", vec![json!("https://example.org")]),
            ("secrets", "get", vec![json!("api_token")]),
        ] {
            let err = host
                .call_host_import(&pid, iface, func, &args)
                .expect_err(&format!("expected permission-denied for {iface}.{func}"));
            match err {
                ComponentImportError::Wit(v) => {
                    assert_eq!(
                        v["tag"], "permission-denied",
                        "expected permission-denied tag for {iface}.{func}, got {v}"
                    );
                }
                other => panic!("expected WIT permission-denied for {iface}.{func}, got {other:?}"),
            }
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
