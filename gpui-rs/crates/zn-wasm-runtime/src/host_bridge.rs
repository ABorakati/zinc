//! Live in-process `zinc:plugin@0.1.0` host-import bridge (`host_bridge`).
//!
//! Connects WASM plugin host-import callbacks directly to Zinc's native Rust crates:
//! - `library.*` -> `zn-db` + `zn-search` + `zn-ops`
//! - `attachments.*` -> `zn-db::db::attachments`
//! - `fulltext.*` -> `zn-search::search::fts` + SQLite `fulltext` table
//! - `schema.*` -> `zn-base::schema`
//! - `cite.*` -> `zn-cite-runtime` (`CiteRuntime`, `generate_bbt_citekey`, `search_styles`)
//! - `translate.*` -> `crate::io_bridge` (`import_text_auto`, `export_items`)
//! - `annotations.*` -> `zn-db::db::annotations` + `zn-pdf-annot`
//! - `reader.*` -> shared [`PluginReaderSnapshot`] state + command queue
//! - `net.send` -> `ureq` 3 via `UreqHttpBackend`, enforcing `zn-plugin-sup::match_net_host`,
//!   strict loopback / local connector port blocking (`23119`, `23120`), and `ZN_OFFLINE=1`
//! - `clipboard.*` -> capability-gated cross-platform clipboard bridge
//! - `shell.open-external` / `shell.open-url` -> strict `http://`/`https://`/`mailto:` scheme validation
//! - `secrets.*` -> per-plugin JSON secret store under `<secrets_dir>/<plugin_id>.json` with redaction
//! - `l10n.*` -> plugin Fluent `.ftl` lookup & `{$var}` placeholder formatting

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zn_base::schema::get_schema;
use zn_base::traits::{HttpBackend, HttpRequest, SqlBackend, SqlValue};
use zn_cite_runtime::{
    CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, generate_bbt_citekey, search_styles,
};
use zn_db::db::annotations::{delete_annotations, get_annotations, upsert_annotations};
use zn_db::db::attachments::{get_attachment_with_base, resolve_stored_path_with_base};
use zn_db::db::collections::list_collections;
use zn_db::db::items::{
    CreateItemOptions, ListOptions, create_item, get_item_detail, list_items, patch_item,
};
use zn_db::db::libraries::USER_LIBRARY;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::db::tags::{add_tags, list_tags, remove_tags};
use zn_ops::maintenance::erase_items;
use zn_pdf_annot::{PdfAnnotation, read_pdf_annotations, write_pdf_annotations};
use zn_plugin_sup::{
    Grants, PluginManifest, evaluate_permission_check, is_known_capability, match_net_host,
    normalize_host,
};
use zn_search::search::fts::{SearchOpts, index_item, remove_item as remove_fts_item, search_items};

use crate::io_bridge::{UreqHttpBackend, export_items, import_text_auto};
use crate::sandbox::{ComponentImportError, base64_decode, base64_encode};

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

/// Live reader state snapshot shared between the GPUI reader pane and `reader.*` plugin imports.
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

/// Shared host context injected into [`crate::PluginHostRuntime`] so in-process WASM plugin
/// host imports operate against Zinc's live database, citation runtime, attachments, reader,
/// clipboard, and per-plugin secrets store.
#[derive(Clone)]
pub struct PluginHostContext {
    /// Optional path to the active SQLite library DB. When `None` (or `":memory:"`),
    /// operations fall back safely to an isolated in-memory `RusqliteBackend`.
    pub db_path: Option<PathBuf>,
    /// Shared citation formatting & citekey runtime.
    pub cite_runtime: Arc<CiteRuntime>,
    /// Optional base directory for resolving `attachments:<rel>` paths.
    pub attachments_base_dir: Option<PathBuf>,
    /// Optional directory for per-plugin secret JSON files (`<secrets_dir>/<plugin_id>.json`).
    pub secrets_dir: Option<PathBuf>,
    /// Live reader snapshot & pending plugin control commands.
    pub reader_state: Arc<Mutex<PluginReaderSnapshot>>,
    /// In-memory / host-synced clipboard buffer.
    pub clipboard: Arc<Mutex<String>>,
    /// Active UI locale tag (default `"en-US"`).
    pub locale: Arc<Mutex<String>>,
    /// Persistent in-memory SQLite fallback when `db_path` is `None` or `":memory:"`.
    memory_db: Arc<Mutex<Option<RusqliteBackend>>>,
    /// In-memory fallback secret store when no `secrets_dir` is configured.
    memory_secrets: Arc<Mutex<BTreeMap<String, BTreeMap<String, String>>>>,
    /// Optional override for `shell.open-external` (used in tests or custom host launchers).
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
    /// Creates a new live [`PluginHostContext`].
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
            memory_db: Arc::new(Mutex::new(None)),
            memory_secrets: Arc::new(Mutex::new(BTreeMap::new())),
            shell_open_handler: None,
        }
    }

    /// Creates an isolated in-memory [`PluginHostContext`] suitable for demo mode and offline tests.
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Replaces the custom `shell.open-external` handler (e.g. to capture URLs in tests).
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

    /// Redacts any secret values stored for `plugin_id` from `text` before logging or reporting.
    pub fn redact_secrets(
        &self,
        plugin_id: &str,
        fallback_secrets_dir: Option<&Path>,
        text: &str,
    ) -> String {
        let dir = self.secrets_dir.as_deref().or(fallback_secrets_dir);
        let secrets = self.load_secrets_map(plugin_id, dir);
        let mut out = text.to_owned();
        for val in secrets.values() {
            if !val.is_empty() {
                out = out.replace(val, "[REDACTED]");
            }
        }
        out
    }

    /// Runs `f` against either the file-backed SQLite DB (read-only when `writable == false`,
    /// read-write when `writable == true`) or the persistent in-memory fallback DB.
    pub fn with_db<T, F>(&self, writable: bool, f: F) -> Result<T, ComponentImportError>
    where
        F: FnOnce(&RusqliteBackend) -> Result<T, ComponentImportError>,
    {
        if let Some(ref path) = self.db_path {
            let path_str = path.to_string_lossy();
            let db = if !writable && path.is_file() {
                let ro = RusqliteBackend::open_readonly(&path_str)
                    .map_err(|e| ComponentImportError::wit("internal", format!("open db ro: {e}")))?;
                let _ = ro.execute_batch("PRAGMA busy_timeout = 10000;");
                ro
            } else if path.is_file() {
                RusqliteBackend::open_existing(&path_str)
                    .map_err(|e| ComponentImportError::wit("internal", format!("open db rw: {e}")))?
            } else {
                RusqliteBackend::open_library(&path_str)
                    .map_err(|e| ComponentImportError::wit("internal", format!("init db: {e}")))?
            };
            return f(&db);
        }

        let mut guard = self
            .memory_db
            .lock()
            .map_err(|_| ComponentImportError::Trap("in-memory db mutex poisoned".to_owned()))?;
        if guard.is_none() {
            let mem = RusqliteBackend::open_library(":memory:")
                .map_err(|e| ComponentImportError::wit("internal", format!("init mem db: {e}")))?;
            *guard = Some(mem);
        }
        let db = guard
            .as_ref()
            .ok_or_else(|| ComponentImportError::wit("internal", "in-memory db missing"))?;
        f(db)
    }

    fn load_secrets_map(&self, plugin_id: &str, dir: Option<&Path>) -> BTreeMap<String, String> {
        if let Some(d) = dir {
            let path = secrets_file_for(d, plugin_id);
            if let Ok(raw) = fs::read_to_string(path) {
                if let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(&raw) {
                    return map;
                }
            }
            return BTreeMap::new();
        }
        self.memory_secrets
            .lock()
            .ok()
            .and_then(|m| m.get(plugin_id).cloned())
            .unwrap_or_default()
    }

    fn save_secrets_map(
        &self,
        plugin_id: &str,
        dir: Option<&Path>,
        map: &BTreeMap<String, String>,
    ) -> Result<(), ComponentImportError> {
        if let Some(d) = dir {
            let path = secrets_file_for(d, plugin_id);
            write_json_atomic(&path, map)
                .map_err(|e| ComponentImportError::wit("internal", format!("persist secrets: {e}")))?;
            return Ok(());
        }
        let mut guard = self
            .memory_secrets
            .lock()
            .map_err(|_| ComponentImportError::Trap("secrets mutex poisoned".to_owned()))?;
        guard.insert(plugin_id.to_owned(), map.clone());
        Ok(())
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

/// Dispatches a live `zinc:plugin@0.1.0` host-import call through `ctx`, enforcing all
/// `zn-plugin-sup` capability and network rules.
///
/// Returns `Ok(Some(value))` when handled, `Ok(None)` when `(short_iface, kebab_func)` is not
/// owned by `host_bridge`, or `Err(ComponentImportError)` on permission denial / error.
pub fn dispatch_host_import(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    short_iface: &str,
    kebab_func: &str,
    args: &[Value],
) -> Result<Option<Value>, ComponentImportError> {
    match short_iface {
        "library" => handle_library(ctx, meta, kebab_func, args).map(Some),
        "attachments" => handle_attachments(ctx, meta, kebab_func, args).map(Some),
        "fulltext" => handle_fulltext(ctx, meta, kebab_func, args).map(Some),
        "schema" => handle_schema(kebab_func, args).map(Some),
        "cite" => handle_cite(ctx, meta, kebab_func, args).map(Some),
        "translate" => handle_translate(ctx, meta, kebab_func, args).map(Some),
        "annotations" => handle_annotations(ctx, meta, kebab_func, args).map(Some),
        "reader" => match kebab_func {
            "get-state" | "control" => handle_reader(ctx, meta, kebab_func, args).map(Some),
            _ => Ok(None),
        },
        "net" => match kebab_func {
            "send" => handle_net_send(meta, args).map(Some),
            _ => Ok(None),
        },
        "clipboard" => handle_clipboard(ctx, meta, kebab_func, args).map(Some),
        "shell" => handle_shell(ctx, meta, kebab_func, args).map(Some),
        "secrets" => handle_secrets(ctx, meta, kebab_func, args).map(Some),
        "l10n" => handle_l10n(ctx, meta, kebab_func, args).map(Some),
        _ => Ok(None),
    }
}

// ============================================================================
// Capability & Network Enforcement Helpers
// ============================================================================

fn flatten_grants(grants: &Grants) -> Vec<String> {
    let mut out = Vec::with_capacity(grants.capabilities.len() + grants.net_hosts.len());
    out.extend(grants.capabilities.iter().cloned());
    for h in &grants.net_hosts {
        out.push(format!("{}{h}", zn_plugin_sup::NET_PREFIX));
    }
    out
}

fn require_any_cap(grants: Option<&Grants>, required: &[&str]) -> Result<(), ComponentImportError> {
    if let Some(g) = grants {
        let flat = flatten_grants(g);
        for &cap in required {
            if is_known_capability(cap) {
                if evaluate_permission_check(&flat, cap) {
                    return Ok(());
                }
            } else if g.capabilities.iter().any(|c| c == cap) {
                return Ok(());
            }
        }
    }
    let primary = required.first().copied().unwrap_or("unknown");
    Err(ComponentImportError::permission_denied(primary))
}

fn core_err_to_import_err(err: zn_base::error::CoreError) -> ComponentImportError {
    match err {
        zn_base::error::CoreError::Http { status: 404, message, .. } => {
            ComponentImportError::not_found(message)
        }
        zn_base::error::CoreError::Http { status: 400, message, .. } => {
            ComponentImportError::invalid_argument(message)
        }
        zn_base::error::CoreError::Http { status: 403, message, .. } => {
            ComponentImportError::wit("read-only", message)
        }
        other => ComponentImportError::wit("internal", other.to_string()),
    }
}

// ============================================================================
// 1. library.*
// ============================================================================

fn handle_library(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    match func {
        "get-item" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let key = extract_str_arg(args, 0, &["key", "itemKey"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing item key"))?;
            ctx.with_db(false, |db| {
                let det = get_item_detail(db, key).map_err(core_err_to_import_err)?;
                Ok(det
                    .map(|d| serde_json::to_value(d).unwrap_or(Value::Null))
                    .unwrap_or(Value::Null))
            })
        }
        "get-items" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let keys = extract_string_list_arg(args, 0, &["keys", "itemKeys"]);
            ctx.with_db(false, |db| {
                let mut out = Vec::with_capacity(keys.len());
                for k in &keys {
                    if let Some(det) = get_item_detail(db, k).map_err(core_err_to_import_err)? {
                        out.push(serde_json::to_value(det).unwrap_or(Value::Null));
                    }
                }
                Ok(Value::Array(out))
            })
        }
        "list-items" | "query-items" | "get-summaries" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let opts = parse_list_options(args.first());
            ctx.with_db(false, |db| {
                let list = list_items(db, &opts).map_err(core_err_to_import_err)?;
                Ok(serde_json::to_value(list).unwrap_or_else(|_| json!({ "total": 0, "items": [] })))
            })
        }
        "query-keys" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let opts = parse_list_options(args.first());
            ctx.with_db(false, |db| {
                let list = list_items(db, &opts).map_err(core_err_to_import_err)?;
                let keys: Vec<Value> = list.items.into_iter().map(|i| Value::String(i.key)).collect();
                Ok(Value::Array(keys))
            })
        }
        "count-items" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let mut opts = parse_list_options(args.first());
            opts.limit = Some(1);
            ctx.with_db(false, |db| {
                let list = list_items(db, &opts).map_err(core_err_to_import_err)?;
                Ok(json!({ "total": list.total }))
            })
        }
        "search-items" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let (query, opts) = parse_search_args(args)?;
            ctx.with_db(false, |db| {
                let res = search_items(db, &query, opts).map_err(core_err_to_import_err)?;
                Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({ "total": 0, "hits": [] })))
            })
        }
        "create-item" => {
            require_any_cap(meta.grants, &["library.write"])?;
            let raw = args
                .first()
                .and_then(Value::as_object)
                .ok_or_else(|| ComponentImportError::invalid_argument("item payload must be an object"))?;
            let (mut data, library_id, custom_key) = if let Some(inner) = raw.get("data").and_then(Value::as_object) {
                (
                    inner.clone(),
                    raw.get("library").or_else(|| raw.get("libraryId")).and_then(Value::as_i64),
                    raw.get("key").and_then(Value::as_str).map(str::to_owned),
                )
            } else {
                (
                    raw.clone(),
                    args.get(1).and_then(Value::as_i64),
                    raw.get("key").and_then(Value::as_str).map(str::to_owned),
                )
            };
            data.entry("itemType".to_owned())
                .or_insert_with(|| Value::String("journalArticle".to_owned()));
            ctx.with_db(true, |db| {
                let detail = create_item(
                    db,
                    &data,
                    library_id,
                    CreateItemOptions {
                        key: custom_key,
                        now_iso: None,
                    },
                )
                .map_err(core_err_to_import_err)?;
                if let Some(key) = detail.data.get("key").and_then(Value::as_str) {
                    let _ = index_item(db, key);
                }
                Ok(serde_json::to_value(detail).unwrap_or(Value::Null))
            })
        }
        "patch-item" | "update-item" => {
            require_any_cap(meta.grants, &["library.write"])?;
            let (key, patch_map) = if let Some(k) = args.first().and_then(Value::as_str) {
                let p = args
                    .get(1)
                    .and_then(Value::as_object)
                    .ok_or_else(|| ComponentImportError::invalid_argument("patch must be an object"))?;
                (k.to_owned(), p.clone())
            } else if let Some(obj) = args.first().and_then(Value::as_object) {
                let k = obj
                    .get("key")
                    .or_else(|| obj.get("itemKey"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing item key"))?;
                let p = obj
                    .get("patch")
                    .or_else(|| obj.get("data"))
                    .and_then(Value::as_object)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing patch object"))?;
                (k.to_owned(), p.clone())
            } else {
                return Err(ComponentImportError::invalid_argument(
                    "expected (key, patch) or {key, patch}",
                ));
            };
            ctx.with_db(true, |db| {
                let detail = patch_item(db, &key, &patch_map).map_err(core_err_to_import_err)?;
                let _ = index_item(db, &key);
                Ok(serde_json::to_value(detail).unwrap_or(Value::Null))
            })
        }
        "delete-item" => {
            let permanent = args
                .get(1)
                .and_then(Value::as_bool)
                .or_else(|| {
                    args.first()
                        .and_then(|v| v.get("permanent"))
                        .and_then(Value::as_bool)
                })
                .unwrap_or(false);
            if permanent {
                require_any_cap(meta.grants, &["library.erase", "library.write"])?;
            } else {
                require_any_cap(meta.grants, &["library.write", "library.trash"])?;
            }
            let key = extract_str_arg(args, 0, &["key", "itemKey"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing item key"))?
                .to_owned();
            ctx.with_db(true, |db| {
                if permanent {
                    let _ = remove_fts_item(db, &key);
                    let res = erase_items(db, std::slice::from_ref(&key), None)
                        .map_err(core_err_to_import_err)?;
                    Ok(json!({ "deleted": true, "permanent": true, "key": key, "erased": res.erased }))
                } else {
                    let mut patch = Map::new();
                    patch.insert("deleted".to_owned(), Value::Bool(true));
                    let _ = patch_item(db, &key, &patch).map_err(core_err_to_import_err)?;
                    Ok(json!({ "deleted": true, "permanent": false, "key": key }))
                }
            })
        }
        "list-collections" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let lib_id = args
                .first()
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.get("library").and_then(Value::as_i64))
                        .or_else(|| v.get("libraryId").and_then(Value::as_i64))
                })
                .unwrap_or(USER_LIBRARY);
            ctx.with_db(false, |db| {
                let cols = list_collections(db, lib_id).map_err(core_err_to_import_err)?;
                Ok(serde_json::to_value(cols).unwrap_or_else(|_| json!([])))
            })
        }
        "list-tags" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let lib_id = args
                .first()
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.get("library").and_then(Value::as_i64))
                        .or_else(|| v.get("libraryId").and_then(Value::as_i64))
                })
                .unwrap_or(USER_LIBRARY);
            ctx.with_db(false, |db| {
                let tags = list_tags(db, lib_id).map_err(core_err_to_import_err)?;
                Ok(serde_json::to_value(tags).unwrap_or_else(|_| json!([])))
            })
        }
        "add-tags" => {
            require_any_cap(meta.grants, &["library.write"])?;
            let (key, tags) = extract_key_and_tags(args)?;
            ctx.with_db(true, |db| {
                add_tags(db, &key, &tags).map_err(core_err_to_import_err)?;
                let _ = index_item(db, &key);
                Ok(json!({ "ok": true, "key": key, "added": tags }))
            })
        }
        "remove-tags" => {
            require_any_cap(meta.grants, &["library.write"])?;
            let (key, tags) = extract_key_and_tags(args)?;
            ctx.with_db(true, |db| {
                remove_tags(db, &key, &tags).map_err(core_err_to_import_err)?;
                let _ = index_item(db, &key);
                Ok(json!({ "ok": true, "key": key, "removed": tags }))
            })
        }
        "apply" => {
            require_any_cap(meta.grants, &["library.write"])?;
            let ops = args
                .first()
                .and_then(|v| v.as_array().or_else(|| v.get("ops").and_then(Value::as_array)))
                .ok_or_else(|| ComponentImportError::invalid_argument("apply expects an ops array"))?;
            let mut results = Vec::with_capacity(ops.len());
            for op in ops {
                let kind = op
                    .get("op")
                    .or_else(|| op.get("tag"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let r = match kind {
                    "create" | "create-item" => handle_library(ctx, meta, "create-item", std::slice::from_ref(op))?,
                    "patch" | "patch-item" | "update-item" => handle_library(ctx, meta, "patch-item", std::slice::from_ref(op))?,
                    "delete" | "delete-item" => handle_library(ctx, meta, "delete-item", std::slice::from_ref(op))?,
                    "add-tags" => handle_library(ctx, meta, "add-tags", std::slice::from_ref(op))?,
                    "remove-tags" => handle_library(ctx, meta, "remove-tags", std::slice::from_ref(op))?,
                    other => {
                        return Err(ComponentImportError::invalid_argument(format!(
                            "unknown library.apply op '{other}'"
                        )));
                    }
                };
                results.push(r);
            }
            Ok(json!({ "applied": results.len(), "results": results }))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported library function '{other}'"
        ))),
    }
}

// ============================================================================
// 2. attachments.*
// ============================================================================

fn handle_attachments(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    require_any_cap(meta.grants, &["attachments.read", "library.files.read", "library.read"])?;
    let base_dir = ctx
        .attachments_base_dir
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());

    match func {
        "list-attachments" => {
            let parent_key = extract_str_arg(args, 0, &["parentKey", "itemKey", "parentItem"]);
            ctx.with_db(false, |db| {
                let rows = if let Some(pk) = parent_key {
                    db.query_rows(
                        "SELECT i.key, i.parent_key, i.title, a.link_mode, a.content_type, a.path, a.url
                         FROM items i LEFT JOIN attachments a ON a.item_key = i.key
                         WHERE i.item_type = 'attachment' AND i.deleted = 0 AND i.parent_key = ?
                         ORDER BY i.date_added, i.key",
                        &[SqlValue::Text(pk.to_owned())],
                    )
                } else {
                    db.query_rows(
                        "SELECT i.key, i.parent_key, i.title, a.link_mode, a.content_type, a.path, a.url
                         FROM items i LEFT JOIN attachments a ON a.item_key = i.key
                         WHERE i.item_type = 'attachment' AND i.deleted = 0
                         ORDER BY i.date_added, i.key LIMIT 500",
                        &[],
                    )
                }
                .map_err(core_err_to_import_err)?;

                let list: Vec<Value> = rows
                    .into_iter()
                    .map(|r| {
                        let resolved =
                            resolve_stored_path_with_base(r.get_str("path"), base_dir.as_deref());
                        json!({
                            "key": r.get_str("key").unwrap_or(""),
                            "parentKey": r.get_str("parent_key"),
                            "title": r.get_str("title").unwrap_or(""),
                            "linkMode": r.get_str("link_mode").unwrap_or("linked_url"),
                            "contentType": r.get_str("content_type"),
                            "path": resolved,
                            "url": r.get_str("url"),
                        })
                    })
                    .collect();
                Ok(Value::Array(list))
            })
        }
        "get-attachment" => {
            let key = extract_str_arg(args, 0, &["key", "attachmentKey"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing attachment key"))?;
            ctx.with_db(false, |db| {
                let att = get_attachment_with_base(db, key, base_dir.as_deref())
                    .map_err(core_err_to_import_err)?;
                Ok(att
                    .map(|a| {
                        json!({
                            "key": a.item_key,
                            "linkMode": a.link_mode,
                            "contentType": a.content_type,
                            "path": a.path,
                            "url": a.url,
                        })
                    })
                    .unwrap_or(Value::Null))
            })
        }
        "read-attachment-meta" => {
            let key = extract_str_arg(args, 0, &["key", "attachmentKey"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing attachment key"))?;
            ctx.with_db(false, |db| {
                let att = get_attachment_with_base(db, key, base_dir.as_deref())
                    .map_err(core_err_to_import_err)?
                    .ok_or_else(|| ComponentImportError::not_found("attachment not found"))?;
                let (exists, size_bytes) = match att.path.as_deref() {
                    Some(p) if !p.is_empty() => match fs::metadata(p) {
                        Ok(md) => (true, Some(md.len())),
                        Err(_) => (false, None),
                    },
                    _ => (false, None),
                };
                Ok(json!({
                    "key": att.item_key,
                    "linkMode": att.link_mode,
                    "contentType": att.content_type,
                    "path": att.path,
                    "url": att.url,
                    "exists": exists,
                    "sizeBytes": size_bytes,
                }))
            })
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported attachments function '{other}'"
        ))),
    }
}

// ============================================================================
// 3. fulltext.*
// ============================================================================

fn handle_fulltext(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    require_any_cap(meta.grants, &["fulltext.read", "library.fulltext.read"])?;
    match func {
        "search" => {
            let (query, opts) = parse_search_args(args)?;
            ctx.with_db(false, |db| {
                let res = search_items(db, &query, opts).map_err(core_err_to_import_err)?;
                Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({ "total": 0, "hits": [] })))
            })
        }
        "get-text" => {
            let key = extract_str_arg(args, 0, &["key", "itemKey", "attachmentKey"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing item or attachment key"))?;
            let max_chars = args
                .get(1)
                .and_then(Value::as_u64)
                .or_else(|| {
                    args.first()
                        .and_then(|v| v.get("maxChars"))
                        .and_then(Value::as_u64)
                })
                .map(|n| (n as usize).clamp(1, 200_000));
            ctx.with_db(false, |db| {
                // First try direct attachment key in `fulltext`.
                let direct = db
                    .query_rows(
                        "SELECT attachment_key, content, source, indexed_at FROM fulltext WHERE attachment_key = ?",
                        &[SqlValue::Text(key.to_owned())],
                    )
                    .map_err(core_err_to_import_err)?;
                let (mut text, source, indexed_at, att_key) = if let Some(row) = direct.first() {
                    (
                        row.get_str("content").unwrap_or("").to_owned(),
                        row.get_str("source").map(str::to_owned),
                        row.get_str("indexed_at").map(str::to_owned),
                        row.get_str("attachment_key").unwrap_or(key).to_owned(),
                    )
                } else {
                    // Fall back to child attachments of a parent item.
                    let children = db
                        .query_rows(
                            "SELECT f.attachment_key, f.content, f.source, f.indexed_at
                             FROM items a JOIN fulltext f ON f.attachment_key = a.key
                             WHERE a.parent_key = ? AND a.deleted = 0
                             ORDER BY a.date_added, a.key",
                            &[SqlValue::Text(key.to_owned())],
                        )
                        .map_err(core_err_to_import_err)?;
                    let mut combined = String::new();
                    let mut first_source: Option<String> = None;
                    let mut first_indexed: Option<String> = None;
                    let mut first_att = key.to_owned();
                    for (idx, row) in children.iter().enumerate() {
                        if idx == 0 {
                            if let Some(ak) = row.get_str("attachment_key") {
                                first_att = ak.to_owned();
                            }
                            first_source = row.get_str("source").map(str::to_owned);
                            first_indexed = row.get_str("indexed_at").map(str::to_owned);
                        } else if !combined.is_empty() {
                            combined.push_str("\n\n");
                        }
                        if let Some(c) = row.get_str("content") {
                            combined.push_str(c);
                        }
                    }
                    (combined, first_source, first_indexed, first_att)
                };

                let mut truncated = false;
                if let Some(limit) = max_chars {
                    if text.chars().count() > limit {
                        text = text.chars().take(limit).collect();
                        truncated = true;
                    }
                }
                Ok(json!({
                    "key": key,
                    "attachmentKey": att_key,
                    "text": text,
                    "source": source,
                    "indexedAt": indexed_at,
                    "truncated": truncated,
                }))
            })
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported fulltext function '{other}'"
        ))),
    }
}

// ============================================================================
// 4. schema.* (free, read-only Zinc/Zotero schema metadata)
// ============================================================================

fn handle_schema(func: &str, args: &[Value]) -> Result<Value, ComponentImportError> {
    let schema = get_schema();
    match func {
        "list-item-types" => {
            let types: Vec<Value> = schema
                .item_types
                .iter()
                .map(|t| {
                    json!({
                        "itemType": t.item_type,
                        "label": t.label,
                        "fieldCount": t.fields.len(),
                        "creatorTypes": t.creator_types,
                    })
                })
                .collect();
            Ok(Value::Array(types))
        }
        "list-fields" => {
            if let Some(item_type) = extract_str_arg(args, 0, &["itemType", "type"]) {
                let found = schema
                    .item_types
                    .iter()
                    .find(|t| t.item_type == item_type)
                    .ok_or_else(|| {
                        ComponentImportError::not_found(format!("unknown itemType '{item_type}'"))
                    })?;
                return Ok(serde_json::to_value(&found.fields).unwrap_or_else(|_| json!([])));
            }
            let mut entries: Vec<(&String, &String)> = schema.field_labels.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let fields: Vec<Value> = entries
                .into_iter()
                .map(|(field, label)| json!({ "field": field, "label": label }))
                .collect();
            Ok(Value::Array(fields))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported schema function '{other}'"
        ))),
    }
}

// ============================================================================
// 5. cite.*
// ============================================================================

fn handle_cite(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    match func {
        "styles" => {
            require_any_cap(
                meta.grants,
                &["cite.format", "library.cite", "library.cite.styles", "library.read"],
            )?;
            let query = extract_str_arg(args, 0, &["q", "query"]).unwrap_or("");
            let category = args
                .first()
                .and_then(|v| v.get("category").or_else(|| v.get("format")))
                .and_then(Value::as_str);
            let limit = args
                .first()
                .and_then(|v| v.get("limit"))
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, 500));

            let mut entries = search_styles(query, category);
            if let Some(lim) = limit {
                entries.truncate(lim);
            }
            let styles: Vec<Value> = entries
                .into_iter()
                .map(|s| {
                    json!({
                        "id": s.id,
                        "title": s.title,
                        "category": s.category,
                        "defaultLocale": s.default_locale,
                        "isCustom": s.is_custom,
                    })
                })
                .collect();
            Ok(Value::Array(styles))
        }
        "format" => {
            require_any_cap(meta.grants, &["cite.format", "library.cite", "library.read"])?;
            let obj = args
                .first()
                .and_then(Value::as_object)
                .ok_or_else(|| ComponentImportError::invalid_argument("cite.format expects an options object"))?;
            let style = obj
                .get("style")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("apa");
            let format = match obj
                .get("format")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("html") => CiteOutputFormat::Html,
                _ => CiteOutputFormat::Text,
            };
            let engine = match obj
                .get("engine")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("hayagriva") => CiteRuntimeEngine::Hayagriva,
                Some("citeproc-rs") | Some("citeproc_rs") => CiteRuntimeEngine::CiteprocRs,
                _ => CiteRuntimeEngine::CiteprocJs,
            };

            let mut items: Vec<Value> = Vec::new();
            if let Some(key_arr) = obj
                .get("itemKeys")
                .or_else(|| obj.get("keys"))
                .and_then(Value::as_array)
            {
                let keys: Vec<String> = key_arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !keys.is_empty() {
                    let loaded = ctx.with_db(false, |db| {
                        let mut acc = Vec::new();
                        for k in &keys {
                            if let Some(det) = get_item_detail(db, k).map_err(core_err_to_import_err)? {
                                acc.push(Value::Object(det.data));
                            }
                        }
                        Ok(acc)
                    })?;
                    items.extend(loaded);
                }
            }
            if items.is_empty() {
                if let Some(inline) = obj.get("items").and_then(Value::as_array) {
                    items.extend(inline.iter().cloned());
                }
            }

            let formatted = ctx
                .cite_runtime
                .format_items(engine, style, &items, format)
                .map_err(|e| ComponentImportError::wit("internal", format!("cite.format failed: {e}")))?;
            Ok(json!({
                "style": style,
                "engine": match formatted.engine_used {
                    CiteRuntimeEngine::CiteprocJs => "citeproc-js",
                    CiteRuntimeEngine::Hayagriva => "hayagriva",
                    CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
                },
                "format": match format {
                    CiteOutputFormat::Text => "text",
                    CiteOutputFormat::Html => "html",
                },
                "citation": formatted.citation,
                "bibliography": formatted.bibliography,
                "elapsedMs": formatted.elapsed_ms,
            }))
        }
        "citekey" => {
            require_any_cap(meta.grants, &["cite.format", "library.cite", "library.read"])?;
            let pattern = args
                .get(1)
                .and_then(Value::as_str)
                .or_else(|| args.first().and_then(|v| v.get("pattern")).and_then(Value::as_str));

            let item_val = if let Some(key) = args.first().and_then(Value::as_str) {
                ctx.with_db(false, |db| {
                    let det = get_item_detail(db, key)
                        .map_err(core_err_to_import_err)?
                        .ok_or_else(|| ComponentImportError::not_found("item not found"))?;
                    Ok(Value::Object(det.data))
                })?
            } else if let Some(obj) = args.first().and_then(Value::as_object) {
                if let Some(inline) = obj.get("item") {
                    inline.clone()
                } else if let Some(key) = obj
                    .get("key")
                    .or_else(|| obj.get("itemKey"))
                    .and_then(Value::as_str)
                {
                    if obj.contains_key("title") || obj.contains_key("itemType") {
                        Value::Object(obj.clone())
                    } else {
                        ctx.with_db(false, |db| {
                            let det = get_item_detail(db, key)
                                .map_err(core_err_to_import_err)?
                                .ok_or_else(|| ComponentImportError::not_found("item not found"))?;
                            Ok(Value::Object(det.data))
                        })?
                    }
                } else {
                    Value::Object(obj.clone())
                }
            } else {
                return Err(ComponentImportError::invalid_argument(
                    "cite.citekey expects an item key or item object",
                ));
            };

            let key = generate_bbt_citekey(&item_val, pattern);
            Ok(json!({ "citekey": key }))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported cite function '{other}'"
        ))),
    }
}

// ============================================================================
// 6. translate.*
// ============================================================================

fn handle_translate(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    require_any_cap(meta.grants, &["translate.run", "library.translate"])?;
    match func {
        "import" => {
            let text = extract_str_arg(args, 0, &["text", "input"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing bibliographic text"))?;
            let items = import_text_auto(text)
                .map_err(|e| ComponentImportError::invalid_argument(format!("import failed: {e}")))?;
            Ok(json!({
                "count": items.len(),
                "items": items,
            }))
        }
        "export" => {
            let (items, format) = if let Some(arr) = args.first().and_then(Value::as_array) {
                let fmt = args.get(1).and_then(Value::as_str).unwrap_or("bibtex");
                (arr.clone(), fmt.to_owned())
            } else if let Some(obj) = args.first().and_then(Value::as_object) {
                let fmt = obj
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("bibtex")
                    .to_owned();
                let mut resolved = Vec::new();
                if let Some(arr) = obj.get("items").and_then(Value::as_array) {
                    resolved.extend(arr.iter().cloned());
                } else if let Some(key_arr) = obj
                    .get("itemKeys")
                    .or_else(|| obj.get("keys"))
                    .and_then(Value::as_array)
                {
                    let keys: Vec<String> = key_arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    let loaded = ctx.with_db(false, |db| {
                        let mut acc = Vec::new();
                        for k in &keys {
                            if let Some(det) = get_item_detail(db, k).map_err(core_err_to_import_err)? {
                                acc.push(Value::Object(det.data));
                            }
                        }
                        Ok(acc)
                    })?;
                    resolved.extend(loaded);
                }
                (resolved, fmt)
            } else {
                return Err(ComponentImportError::invalid_argument(
                    "translate.export expects (items, format) or {items|itemKeys, format}",
                ));
            };

            let text = export_items(&items, &format)
                .map_err(|e| ComponentImportError::invalid_argument(format!("export failed: {e}")))?;
            Ok(json!({
                "format": format,
                "text": text,
            }))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported translate function '{other}'"
        ))),
    }
}

// ============================================================================
// 7. annotations.*
// ============================================================================

fn handle_annotations(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    let base_dir = ctx
        .attachments_base_dir
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());

    match func {
        "list" | "list-annotations" | "get-annotations" => {
            require_any_cap(meta.grants, &["annotations.read"])?;
            let att_key = extract_str_arg(args, 0, &["attachmentKey", "key"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing attachment key"))?;
            let include_pdf = args
                .first()
                .and_then(|v| v.get("includePdf"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            ctx.with_db(false, |db| {
                let mut anns = get_annotations(db, att_key).map_err(core_err_to_import_err)?;
                if include_pdf && anns.is_empty() {
                    if let Ok(Some(att)) = get_attachment_with_base(db, att_key, base_dir.as_deref()) {
                        if let Some(path) = att.path.as_deref() {
                            if let Ok(bytes) = fs::read(path) {
                                if let Ok(pdf_anns) = read_pdf_annotations(&bytes) {
                                    anns = pdf_anns
                                        .into_iter()
                                        .filter_map(|a| serde_json::to_value(a).ok())
                                        .collect();
                                }
                            }
                        }
                    }
                }
                Ok(Value::Array(anns))
            })
        }
        "create" | "create-annotations" | "update-annotations" => {
            require_any_cap(meta.grants, &["annotations.write"])?;
            let (att_key, mut anns, write_to_pdf) = if let Some(k) = args.first().and_then(Value::as_str) {
                let raw = args
                    .get(1)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing annotation payload"))?;
                let list = match raw {
                    Value::Array(a) => a.clone(),
                    Value::Object(_) => vec![raw.clone()],
                    _ => {
                        return Err(ComponentImportError::invalid_argument(
                            "annotation must be an object or array",
                        ));
                    }
                };
                let write_pdf = args.get(2).and_then(Value::as_bool).unwrap_or(false);
                (k.to_owned(), list, write_pdf)
            } else if let Some(obj) = args.first().and_then(Value::as_object) {
                let k = obj
                    .get("attachmentKey")
                    .or_else(|| obj.get("key"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing attachmentKey"))?;
                let list = if let Some(arr) = obj.get("annotations").and_then(Value::as_array) {
                    arr.clone()
                } else if let Some(one) = obj.get("annotation") {
                    vec![one.clone()]
                } else {
                    return Err(ComponentImportError::invalid_argument(
                        "missing annotation or annotations array",
                    ));
                };
                let write_pdf = obj.get("writeToPdf").and_then(Value::as_bool).unwrap_or(false);
                (k.to_owned(), list, write_pdf)
            } else {
                return Err(ComponentImportError::invalid_argument(
                    "expected (attachmentKey, annotation) or {attachmentKey, annotation|annotations}",
                ));
            };

            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            for (idx, ann) in anns.iter_mut().enumerate() {
                if let Some(map) = ann.as_object_mut() {
                    let has_id = map
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty());
                    if !has_id {
                        map.insert("id".to_owned(), json!(format!("ANN{:X}{}", ts & 0xFFFFF, idx)));
                    }
                    map.entry("type".to_owned())
                        .or_insert_with(|| Value::String("highlight".to_owned()));
                    map.entry("position".to_owned())
                        .or_insert_with(|| json!({ "pageIndex": 0 }));
                }
            }

            ctx.with_db(true, |db| {
                upsert_annotations(db, &att_key, &anns).map_err(core_err_to_import_err)?;
                if write_to_pdf {
                    if let Ok(Some(att)) = get_attachment_with_base(db, &att_key, base_dir.as_deref()) {
                        if let Some(path) = att.path.as_deref() {
                            if let Ok(pdf_bytes) = fs::read(path) {
                                let typed: Vec<PdfAnnotation> = anns
                                    .iter()
                                    .filter_map(|v| serde_json::from_value::<PdfAnnotation>(v.clone()).ok())
                                    .collect();
                                if !typed.is_empty() {
                                    if let Ok(updated) = write_pdf_annotations(&pdf_bytes, &typed) {
                                        let _ = fs::write(path, updated);
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(json!({ "ok": true, "attachmentKey": att_key, "annotations": anns }))
            })
        }
        "remove-annotations" => {
            require_any_cap(meta.grants, &["annotations.write"])?;
            let att_key = extract_str_arg(args, 0, &["attachmentKey", "key"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing attachment key"))?;
            let ids = if args.first().is_some_and(Value::is_string) {
                extract_string_list_arg(args, 1, &["ids"])
            } else {
                extract_string_list_arg(args, 0, &["ids"])
            };
            ctx.with_db(true, |db| {
                delete_annotations(db, att_key, &ids).map_err(core_err_to_import_err)?;
                Ok(json!({ "ok": true, "removed": ids.len() }))
            })
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported annotations function '{other}'"
        ))),
    }
}

// ============================================================================
// 8. reader.* (get-state, control)
// ============================================================================

fn handle_reader(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    match func {
        "get-state" => {
            require_any_cap(meta.grants, &["reader.read"])?;
            let snap = ctx
                .reader_state
                .lock()
                .map_err(|_| ComponentImportError::Trap("reader state mutex poisoned".to_owned()))?
                .clone();
            Ok(serde_json::to_value(snap).unwrap_or(Value::Null))
        }
        "control" => {
            require_any_cap(meta.grants, &["reader.control"])?;
            let raw = args
                .first()
                .ok_or_else(|| ComponentImportError::invalid_argument("missing reader control command"))?;
            let (action, obj) = if let Some(s) = raw.as_str() {
                (s.to_ascii_lowercase(), args.get(1).and_then(Value::as_object))
            } else if let Some(map) = raw.as_object() {
                let a = map
                    .get("action")
                    .or_else(|| map.get("command"))
                    .or_else(|| map.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                (a, Some(map))
            } else {
                return Err(ComponentImportError::invalid_argument(
                    "reader.control expects a command object or (action, payload)",
                ));
            };

            let cmd = match action.as_str() {
                "jump" | "goto" | "go-to-page" | "set-page" => {
                    let page = obj
                        .and_then(|o| o.get("page").or_else(|| o.get("pageIndex")))
                        .and_then(Value::as_u64)
                        .ok_or_else(|| ComponentImportError::invalid_argument("jump command requires page"))?
                        as usize;
                    PluginReaderCommand::Jump { page }
                }
                "zoom" | "set-zoom" => {
                    let zoom = obj
                        .and_then(|o| o.get("zoom").or_else(|| o.get("scale")))
                        .and_then(Value::as_f64)
                        .filter(|z| z.is_finite() && *z > 0.05 && *z <= 10.0)
                        .ok_or_else(|| ComponentImportError::invalid_argument("zoom must be between 0.05 and 10.0"))?;
                    PluginReaderCommand::Zoom { zoom }
                }
                "highlight" => {
                    let text = obj
                        .and_then(|o| o.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let page = obj
                        .and_then(|o| o.get("page").or_else(|| o.get("pageIndex")))
                        .and_then(Value::as_u64)
                        .map(|p| p as usize);
                    let color = obj
                        .and_then(|o| o.get("color"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    PluginReaderCommand::Highlight { text, page, color }
                }
                other if !other.is_empty() => PluginReaderCommand::Custom {
                    name: other.to_owned(),
                    payload: raw.clone(),
                },
                _ => {
                    return Err(ComponentImportError::invalid_argument(
                        "reader.control missing action",
                    ));
                }
            };

            let mut snap = ctx
                .reader_state
                .lock()
                .map_err(|_| ComponentImportError::Trap("reader state mutex poisoned".to_owned()))?;
            match &cmd {
                PluginReaderCommand::Jump { page } => snap.page = *page,
                PluginReaderCommand::Zoom { zoom } => snap.zoom = *zoom,
                PluginReaderCommand::Highlight { text, .. } => {
                    if !text.is_empty() {
                        snap.selection_text = Some(text.clone());
                    }
                }
                PluginReaderCommand::Custom { .. } => {}
            }
            snap.pending_commands.push(cmd);
            Ok(json!({
                "ok": true,
                "queued": true,
                "pendingCount": snap.pending_commands.len(),
            }))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported reader function '{other}'"
        ))),
    }
}

// ============================================================================
// 9. net.send (strict match_net_host + loopback/23119/23120 block + ZN_OFFLINE)
// ============================================================================

fn extract_host_and_port(url: &str) -> Option<(String, Option<u16>)> {
    let trimmed = url.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    if authority.is_empty() {
        return None;
    }
    let hostport = authority.rsplit('@').next()?;
    if let Some(after_bracket) = hostport.strip_prefix('[') {
        let (v6, tail) = after_bracket.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok());
        Some((normalize_host(v6), port))
    } else if let Some((h, p_str)) = hostport.split_once(':') {
        let port = p_str.parse::<u16>().ok();
        Some((normalize_host(h), port))
    } else {
        Some((normalize_host(hostport), None))
    }
}

fn is_forbidden_loopback_or_local_port(url: &str) -> bool {
    let Some((host, port)) = extract_host_and_port(url) else {
        return true;
    };
    if let Some(p) = port {
        if FORBIDDEN_PLUGIN_PORTS.contains(&p) {
            return true;
        }
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "127.0.0.1"
        || host.starts_with("127.")
        || host == "::1"
        || host == "0.0.0.0"
        || host == "::ffff:127.0.0.1"
        || host == "::ffff:7f00:1"
    {
        return true;
    }
    false
}

fn handle_net_send(meta: &HostCallMeta<'_>, args: &[Value]) -> Result<Value, ComponentImportError> {
    let req = args
        .first()
        .ok_or_else(|| ComponentImportError::invalid_argument("missing http-request"))?;
    let url = req
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ComponentImportError::invalid_argument("missing request url"))?;

    // 1. Always block loopback (`127.0.0.1` / `localhost` / `::1`) and Zinc/Zotero ports 23119 & 23120.
    if is_forbidden_loopback_or_local_port(url) {
        return Err(ComponentImportError::permission_denied("net.hosts"));
    }

    // 2. Strictly enforce `zn-plugin-sup::match_net_host` against granted `net_hosts`.
    let allowed_hosts = meta
        .grants
        .map(|g| g.net_hosts.as_slice())
        .unwrap_or(&[]);
    if match_net_host(allowed_hosts, url).is_none() {
        return Err(ComponentImportError::permission_denied("net.hosts"));
    }

    // 3. Honor `ZN_OFFLINE=1` before making any outbound network socket call.
    if std::env::var("ZN_OFFLINE").as_deref() == Ok("1") {
        return Err(ComponentImportError::unavailable(
            "outbound HTTP net.send disabled in offline mode (ZN_OFFLINE=1)",
        ));
    }

    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let mut headers = BTreeMap::new();
    if let Some(hobj) = req.get("headers").and_then(Value::as_object) {
        for (k, v) in hobj {
            if let Some(s) = v.as_str() {
                headers.insert(k.clone(), s.to_owned());
            }
        }
    } else if let Some(harr) = req.get("headers").and_then(Value::as_array) {
        for pair in harr {
            if let Some(arr) = pair.as_array() {
                if let (Some(k), Some(v)) = (
                    arr.first().and_then(Value::as_str),
                    arr.get(1).and_then(Value::as_str),
                ) {
                    headers.insert(k.to_owned(), v.to_owned());
                }
            }
        }
    }

    let body: Option<Vec<u8>> = match req.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_bytes().to_vec()),
        Some(Value::Object(map)) => map
            .get("$bytes")
            .and_then(Value::as_str)
            .and_then(|s| base64_decode(s).ok()),
        Some(other) => Some(other.to_string().into_bytes()),
    };

    let timeout_ms = req
        .get("timeoutMs")
        .or_else(|| req.get("timeout_ms"))
        .and_then(Value::as_u64)
        .map(|ms| ms.clamp(1_000, 60_000));

    let http = UreqHttpBackend::default();
    let resp = http
        .send(HttpRequest {
            method,
            url: url.to_owned(),
            headers,
            body,
            timeout_ms,
        })
        .map_err(|e| ComponentImportError::unavailable(format!("net.send failed: {e}")))?;

    let text_body = String::from_utf8(resp.body.clone()).ok();
    let b64_body = base64_encode(&resp.body);
    Ok(json!({
        "status": resp.status,
        "headers": resp.headers,
        "text": text_body,
        "body": { "$bytes": b64_body },
    }))
}

// ============================================================================
// 10. clipboard.*
// ============================================================================

fn handle_clipboard(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    match func {
        "read-text" | "read" => {
            require_any_cap(meta.grants, &["clipboard.read"])?;
            let text = ctx
                .clipboard
                .lock()
                .map_err(|_| ComponentImportError::Trap("clipboard mutex poisoned".to_owned()))?
                .clone();
            Ok(Value::String(text))
        }
        "write-text" | "write" => {
            require_any_cap(meta.grants, &["clipboard.write"])?;
            let text = extract_str_arg(args, 0, &["text", "value"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing clipboard text"))?;
            let mut guard = ctx
                .clipboard
                .lock()
                .map_err(|_| ComponentImportError::Trap("clipboard mutex poisoned".to_owned()))?;
            *guard = text.to_owned();
            Ok(Value::Null)
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported clipboard function '{other}'"
        ))),
    }
}

// ============================================================================
// 11. shell.open-external / shell.open-url
// ============================================================================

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
        // Ensure there is a non-empty host after scheme.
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

fn handle_shell(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    match func {
        "open-external" | "open-url" => {
            require_any_cap(meta.grants, &["shell.open", "shell.open-url"])?;
            let raw_url = extract_str_arg(args, 0, &["url"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing url"))?;
            let safe_url = validate_external_shell_url(raw_url)
                .map_err(ComponentImportError::invalid_argument)?;
            if let Some(ref handler) = ctx.shell_open_handler {
                handler(&safe_url)
                    .map_err(|e| ComponentImportError::wit("internal", format!("shell open failed: {e}")))?;
            } else {
                open_external_url_os(&safe_url)
                    .map_err(|e| ComponentImportError::wit("internal", format!("shell open failed: {e}")))?;
            }
            Ok(json!({ "opened": true, "url": safe_url }))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported shell function '{other}'"
        ))),
    }
}

fn open_external_url_os(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

// ============================================================================
// 12. secrets.*
// ============================================================================

fn handle_secrets(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    require_any_cap(meta.grants, &["secrets.use"])?;
    let dir = ctx.secrets_dir.as_deref().or(meta.fallback_secrets_dir);
    match func {
        "get" => {
            let key = extract_str_arg(args, 0, &["key"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing secret key"))?;
            validate_secret_key(key)?;
            let map = ctx.load_secrets_map(meta.plugin_id, dir);
            Ok(map
                .get(key)
                .map(|v| Value::String(v.clone()))
                .unwrap_or(Value::Null))
        }
        "set" => {
            let (key, value) = if let Some(k) = args.first().and_then(Value::as_str) {
                let v = args
                    .get(1)
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing secret value"))?;
                (k, v)
            } else if let Some(obj) = args.first().and_then(Value::as_object) {
                let k = obj
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing secret key"))?;
                let v = obj
                    .get("value")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing secret value"))?;
                (k, v)
            } else {
                return Err(ComponentImportError::invalid_argument(
                    "secrets.set expects (key, value) or {key, value}",
                ));
            };
            validate_secret_key(key)?;
            let mut map = ctx.load_secrets_map(meta.plugin_id, dir);
            map.insert(key.to_owned(), value.to_owned());
            ctx.save_secrets_map(meta.plugin_id, dir, &map)?;
            Ok(json!({ "ok": true }))
        }
        "delete" => {
            let key = extract_str_arg(args, 0, &["key"])
                .ok_or_else(|| ComponentImportError::invalid_argument("missing secret key"))?;
            validate_secret_key(key)?;
            let mut map = ctx.load_secrets_map(meta.plugin_id, dir);
            let removed = map.remove(key).is_some();
            ctx.save_secrets_map(meta.plugin_id, dir, &map)?;
            Ok(json!({ "deleted": removed }))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported secrets function '{other}'"
        ))),
    }
}

fn validate_secret_key(key: &str) -> Result<(), ComponentImportError> {
    if key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err(ComponentImportError::invalid_argument(format!(
            "invalid secret key '{key}'"
        )));
    }
    Ok(())
}

// ============================================================================
// 13. l10n.* (free, Fluent-style `{$var}` placeholder substitution)
// ============================================================================

fn handle_l10n(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> Result<Value, ComponentImportError> {
    match func {
        "locale" => Ok(Value::String(ctx.current_locale())),
        "format" => {
            let (msg_id, vars) = if let Some(id) = args.first().and_then(Value::as_str) {
                (id, args.get(1).and_then(Value::as_object))
            } else if let Some(obj) = args.first().and_then(Value::as_object) {
                let id = obj
                    .get("id")
                    .or_else(|| obj.get("key"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| ComponentImportError::invalid_argument("missing l10n message id"))?;
                (id, obj.get("args").and_then(Value::as_object))
            } else {
                return Err(ComponentImportError::invalid_argument(
                    "l10n.format expects (id, args?) or {id, args?}",
                ));
            };

            let locale = ctx.current_locale();
            let table = load_plugin_l10n_table(meta.plugin_dir, &locale);
            let pattern = table
                .get(msg_id)
                .map(String::as_str)
                .unwrap_or(msg_id);
            let formatted = substitute_fluent_vars(pattern, vars);
            Ok(Value::String(formatted))
        }
        other => Err(ComponentImportError::unavailable(format!(
            "unsupported l10n function '{other}'"
        ))),
    }
}

fn load_plugin_l10n_table(plugin_dir: Option<&Path>, locale: &str) -> BTreeMap<String, String> {
    let mut table = BTreeMap::new();
    let Some(dir) = plugin_dir else {
        return table;
    };
    let locale_root = dir.join("locale");
    if !locale_root.is_dir() {
        return table;
    }

    // Load fallback `en-US` / `en` first, then language prefix, then exact locale so specific overrides fallback.
    let mut candidates: Vec<String> = vec!["en-US".to_owned(), "en".to_owned()];
    if let Some((lang, _)) = locale.split_once('-') {
        let lang_owned = lang.to_owned();
        if !candidates.contains(&lang_owned) {
            candidates.push(lang_owned);
        }
    }
    let exact = locale.to_owned();
    if !candidates.contains(&exact) {
        candidates.push(exact);
    }

    for tag in candidates {
        let tag_dir = locale_root.join(&tag);
        let Ok(entries) = fs::read_dir(&tag_dir) else {
            continue;
        };
        let mut ftl_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("ftl"))
            })
            .collect();
        ftl_paths.sort();
        for ftl in ftl_paths {
            if let Ok(raw) = fs::read_to_string(&ftl) {
                parse_simple_ftl(&raw, &mut table);
            }
        }
    }
    table
}

fn parse_simple_ftl(raw: &str, out: &mut BTreeMap<String, String>) {
    let mut current_key: Option<String> = None;
    let mut current_val = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if (line.starts_with(' ') || line.starts_with('\t')) && current_key.is_some() {
            if !current_val.is_empty() {
                current_val.push('\n');
            }
            current_val.push_str(trimmed);
            continue;
        }
        if let Some(key) = current_key.take() {
            out.insert(key, std::mem::take(&mut current_val));
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                current_key = Some(key.to_owned());
                current_val = v.trim().to_owned();
            }
        }
    }
    if let Some(key) = current_key {
        out.insert(key, current_val);
    }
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

// ============================================================================
// Argument Parsing & Persistence Helpers
// ============================================================================

fn extract_str_arg<'a>(args: &'a [Value], idx: usize, keys: &[&str]) -> Option<&'a str> {
    let val = args.get(idx)?;
    if let Some(s) = val.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t);
        }
    }
    if let Some(obj) = val.as_object() {
        for &k in keys {
            if let Some(s) = obj.get(k).and_then(Value::as_str) {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t);
                }
            }
        }
    }
    None
}

fn extract_string_list_arg(args: &[Value], idx: usize, keys: &[&str]) -> Vec<String> {
    let Some(val) = args.get(idx) else {
        return Vec::new();
    };
    let arr = val.as_array().or_else(|| {
        val.as_object().and_then(|o| {
            keys.iter()
                .find_map(|k| o.get(*k).and_then(Value::as_array))
        })
    });
    arr.map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

fn extract_key_and_tags(args: &[Value]) -> Result<(String, Vec<String>), ComponentImportError> {
    if let Some(key) = args.first().and_then(Value::as_str) {
        let tags = extract_string_list_arg(args, 1, &["tags"]);
        return Ok((key.to_owned(), tags));
    }
    if let Some(obj) = args.first().and_then(Value::as_object) {
        let key = obj
            .get("key")
            .or_else(|| obj.get("itemKey"))
            .and_then(Value::as_str)
            .ok_or_else(|| ComponentImportError::invalid_argument("missing item key"))?;
        let tags = obj
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        return Ok((key.to_owned(), tags));
    }
    Err(ComponentImportError::invalid_argument(
        "expected (key, tags) or {key, tags}",
    ))
}

fn parse_list_options(arg: Option<&Value>) -> ListOptions {
    let Some(obj) = arg.and_then(Value::as_object) else {
        return ListOptions::default();
    };
    let str_vec = |k: &str| -> Vec<String> {
        obj.get(k)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    ListOptions {
        library: obj
            .get("library")
            .or_else(|| obj.get("libraryId"))
            .and_then(Value::as_i64),
        collection: obj.get("collection").and_then(Value::as_str).map(str::to_owned),
        tag: obj.get("tag").and_then(Value::as_str).map(str::to_owned),
        q: obj
            .get("q")
            .or_else(|| obj.get("query"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        qmode: obj.get("qmode").and_then(Value::as_str).map(str::to_owned),
        sort: obj.get("sort").and_then(Value::as_str).map(str::to_owned),
        dir: obj.get("dir").and_then(Value::as_str).map(str::to_owned),
        then: obj.get("then").and_then(Value::as_str).map(str::to_owned),
        limit: obj.get("limit").and_then(Value::as_i64),
        offset: obj.get("offset").and_then(Value::as_i64),
        unfiled: obj.get("unfiled").and_then(Value::as_bool).unwrap_or(false),
        publications: obj.get("publications").and_then(Value::as_bool).unwrap_or(false),
        trash: obj.get("trash").and_then(Value::as_bool).unwrap_or(false),
        fields: str_vec("fields"),
        include: str_vec("include"),
        extra_filter: None,
    }
}

fn parse_search_args(args: &[Value]) -> Result<(String, SearchOpts), ComponentImportError> {
    if let Some(q) = args.first().and_then(Value::as_str) {
        let opts_obj = args.get(1).and_then(Value::as_object);
        let opts = SearchOpts {
            limit: opts_obj.and_then(|o| o.get("limit")).and_then(Value::as_i64),
            offset: opts_obj.and_then(|o| o.get("offset")).and_then(Value::as_i64),
            library: opts_obj
                .and_then(|o| o.get("library").or_else(|| o.get("libraryId")))
                .and_then(Value::as_i64),
        };
        return Ok((q.to_owned(), opts));
    }
    if let Some(obj) = args.first().and_then(Value::as_object) {
        let q = obj
            .get("query")
            .or_else(|| obj.get("q"))
            .and_then(Value::as_str)
            .ok_or_else(|| ComponentImportError::invalid_argument("missing search query"))?;
        let opts = SearchOpts {
            limit: obj.get("limit").and_then(Value::as_i64),
            offset: obj.get("offset").and_then(Value::as_i64),
            library: obj
                .get("library")
                .or_else(|| obj.get("libraryId"))
                .and_then(Value::as_i64),
        };
        return Ok((q.to_owned(), opts));
    }
    Err(ComponentImportError::invalid_argument(
        "search expects a query string or {query, limit?, offset?, library?}",
    ))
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

fn secrets_file_for(secrets_dir: &Path, plugin_id: &str) -> PathBuf {
    secrets_dir.join(format!("{}.json", safe_plugin_filename(plugin_id)))
}

fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let raw = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &raw)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).or_else(|_| fs::write(path, &raw))?;
    Ok(())
}
