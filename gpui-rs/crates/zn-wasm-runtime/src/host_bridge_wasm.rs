//! WebAssembly (`wasm32-unknown-unknown`) counterpart for `host_bridge`.
//!
//! Preserves all public types (`PluginHostContext`, `PluginReaderSnapshot`,
//! `PluginReaderCommand`, `HostCallMeta`) and pure helper functions
//! (`is_supported_host_capability`, `validate_external_shell_url`, `substitute_fluent_vars`)
//! without desktop SQLite, filesystem, or blocking HTTP dependencies.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zn_cite_runtime::CiteRuntime;
use zn_pdf_annot as _;
use zn_plugin_sup::{Grants, PluginManifest, is_known_capability};

use crate::sandbox::ComponentImportError;

/// Ports always refused to plugin HTTP calls (Zinc/Zotero local connector & API listeners).
pub const FORBIDDEN_PLUGIN_PORTS: &[u16] = &[23119, 23120];

/// Extended host-bridge capability aliases accepted alongside the 37 canonical `manifest.schema.json` IDs.
pub const EXTENDED_HOST_CAPABILITIES: &[&str] = &[
    "attachments.read",
    "fulltext.read",
    "cite.format",
    "translate.run",
    "shell.open",
    "secrets.use",
];

/// Returns `true` if `cap` is either a canonical `manifest.schema.json` capability ID
/// or one of the extended host-bridge capability IDs.
pub fn is_supported_host_capability(cap: &str) -> bool {
    is_known_capability(cap) || EXTENDED_HOST_CAPABILITIES.contains(&cap)
}

/// Queued command sent from a plugin via `reader.control` to the active reader view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum PluginReaderCommand {
    Jump {
        page: usize,
    },
    Zoom {
        zoom: f64,
    },
    Highlight {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    Custom {
        name: String,
        #[serde(default)]
        payload: Value,
    },
}

/// Live reader state snapshot shared between the UI reader pane and `reader.*` plugin imports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginReaderSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_attachment_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_item_key: Option<String>,
    pub page: usize,
    pub zoom: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_text: Option<String>,
    #[serde(default)]
    pub pending_commands: Vec<PluginReaderCommand>,
}

impl Default for PluginReaderSnapshot {
    fn default() -> Self {
        Self {
            active_attachment_key: None,
            active_item_key: None,
            page: 0,
            zoom: 1.0,
            selection_text: None,
            pending_commands: Vec::new(),
        }
    }
}

/// Shared host context injected into [`crate::PluginHostRuntime`].
#[derive(Clone)]
pub struct PluginHostContext {
    pub db_path: Option<PathBuf>,
    pub cite_runtime: Arc<CiteRuntime>,
    pub attachments_base_dir: Option<PathBuf>,
    pub secrets_dir: Option<PathBuf>,
    pub reader_state: Arc<Mutex<PluginReaderSnapshot>>,
    pub clipboard: Arc<Mutex<String>>,
    pub locale: Arc<Mutex<String>>,
    memory_secrets: Arc<Mutex<BTreeMap<String, BTreeMap<String, String>>>>,
    pub shell_open_handler: Option<Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>>,
}

impl std::fmt::Debug for PluginHostContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHostContext")
            .field("db_path", &self.db_path)
            .field("attachments_base_dir", &self.attachments_base_dir)
            .field("secrets_dir", &self.secrets_dir)
            .finish()
    }
}

impl Default for PluginHostContext {
    fn default() -> Self {
        Self::new(None, Arc::new(CiteRuntime::new()), None, None)
    }
}

impl PluginHostContext {
    /// Creates a new [`PluginHostContext`].
    pub fn new(
        db_path: Option<PathBuf>,
        cite_runtime: Arc<CiteRuntime>,
        attachments_base_dir: Option<PathBuf>,
        secrets_dir: Option<PathBuf>,
    ) -> Self {
        let normalized_db = db_path.filter(|p| {
            let s = p.to_string_lossy();
            let t = s.trim();
            !t.is_empty() && t != ":memory:"
        });
        Self {
            db_path: normalized_db,
            cite_runtime,
            attachments_base_dir,
            secrets_dir,
            reader_state: Arc::new(Mutex::new(PluginReaderSnapshot::default())),
            clipboard: Arc::new(Mutex::new(String::new())),
            locale: Arc::new(Mutex::new("en-US".to_owned())),
            memory_secrets: Arc::new(Mutex::new(BTreeMap::new())),
            shell_open_handler: None,
        }
    }

    /// Creates an isolated in-memory [`PluginHostContext`].
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Replaces the custom `shell.open-external` handler.
    pub fn with_shell_open_handler<F>(mut self, handler: F) -> Self
    where
        F: Fn(&str) -> Result<(), String> + Send + Sync + 'static,
    {
        self.shell_open_handler = Some(Arc::new(handler));
        self
    }

    /// Sets the active UI locale tag (e.g. `"en-US"`, `"fr"`).
    pub fn set_locale(&self, locale: impl Into<String>) {
        if let Ok(mut g) = self.locale.lock() {
            *g = locale.into();
        }
    }

    /// Reads the current locale tag.
    pub fn current_locale(&self) -> String {
        self.locale
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "en-US".to_owned())
    }

    /// Updates the active reader tab snapshot (preserving pending plugin control commands).
    pub fn set_reader_active(
        &self,
        attachment_key: Option<String>,
        item_key: Option<String>,
        page: usize,
        zoom: f64,
        selection_text: Option<String>,
    ) {
        if let Ok(mut g) = self.reader_state.lock() {
            g.active_attachment_key = attachment_key;
            g.active_item_key = item_key;
            g.page = page;
            g.zoom = zoom;
            g.selection_text = selection_text;
        }
    }

    /// Drains all pending [`PluginReaderCommand`] items queued by plugins via `reader.control`.
    pub fn drain_reader_commands(&self) -> Vec<PluginReaderCommand> {
        self.reader_state
            .lock()
            .map(|mut g| std::mem::take(&mut g.pending_commands))
            .unwrap_or_default()
    }

    /// Redacts any secret values stored in memory for `plugin_id` from `text`.
    pub fn redact_secrets(
        &self,
        plugin_id: &str,
        _fallback_secrets_dir: Option<&Path>,
        text: &str,
    ) -> String {
        let secrets = self
            .memory_secrets
            .lock()
            .ok()
            .and_then(|m| m.get(plugin_id).cloned())
            .unwrap_or_default();
        let mut out = text.to_owned();
        for val in secrets.values() {
            if !val.is_empty() {
                out = out.replace(val, "[REDACTED]");
            }
        }
        out
    }
}

/// Snapshot of plugin-specific metadata passed into [`dispatch_host_import`].
pub struct HostCallMeta<'a> {
    pub plugin_id: &'a str,
    pub grants: Option<&'a Grants>,
    pub manifest: Option<&'a PluginManifest>,
    pub plugin_dir: Option<&'a Path>,
    pub fallback_secrets_dir: Option<&'a Path>,
}

/// Host import dispatch stub on `wasm32-unknown-unknown`.
pub fn dispatch_host_import(
    _ctx: &PluginHostContext,
    _meta: &HostCallMeta<'_>,
    short_iface: &str,
    kebab_func: &str,
    _args: &[Value],
) -> Result<Option<Value>, ComponentImportError> {
    Err(ComponentImportError::unavailable(format!(
        "plugin host import zinc:plugin/{short_iface}#{kebab_func} is unavailable on wasm32"
    )))
}

/// Validates that `url` uses a strictly allowed external scheme (`http://`, `https://`, `mailto:`),
/// blocking `file://`, `javascript:`, `data:`, control characters, and executable/file paths.
pub fn validate_external_shell_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("empty URL".to_owned());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("URL contains control characters".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let rest = &trimmed[trimmed.find("://").unwrap() + 3..];
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() {
            return Err("URL missing host".to_owned());
        }
        return Ok(trimmed.to_owned());
    }
    if lower.starts_with("mailto:") {
        let addr = trimmed[7..].trim();
        if addr.is_empty() || !addr.contains('@') {
            return Err("invalid mailto address".to_owned());
        }
        return Ok(trimmed.to_owned());
    }
    Err(format!(
        "disallowed URL scheme (only http://, https://, and mailto: are permitted): {trimmed}"
    ))
}

/// Substitutes Fluent-style `{$var}` and `{ $var }` placeholders from `vars`.
pub fn substitute_fluent_vars(pattern: &str, vars: Option<&Map<String, Value>>) -> String {
    let Some(map) = vars else {
        return pattern.to_owned();
    };
    if map.is_empty() {
        return pattern.to_owned();
    }
    let mut out = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let inside = after_open[..close].trim();
        if let Some(var_name) = inside.strip_prefix('$') {
            if let Some(val) = map.get(var_name.trim()) {
                match val {
                    Value::String(s) => out.push_str(s),
                    Value::Number(n) => out.push_str(&n.to_string()),
                    Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                    other => out.push_str(&other.to_string()),
                }
            } else {
                out.push('{');
                out.push_str(&after_open[..close]);
                out.push('}');
            }
        } else {
            out.push('{');
            out.push_str(&after_open[..close]);
            out.push('}');
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}
