//! Live in-process `zinc:plugin@0.1.0` host-import bridge (`host_bridge`).
//!
//! Every function takes and returns exactly the shapes of `plugin-api/wit`, in the JSON form
//! `component_val_to_json` produces: camelCase record fields, kebab-case enum and case names,
//! `{tag, val}` variants, `{camelName: true}` flags and `{"$bytes": ...}` for `list<u8>`. A function
//! that is not wired answers `unavailable`, and names that are not in the WIT are not served.
//!
//! - `library.*`, `attachments.*`, `fulltext.*`, `annotations.*` -> `zn-db`, `zn-search`, `zn-ops`
//! - `schema.*`, `cite.*`, `translate.*` -> `zn-base`, `zn-cite-runtime`, `zn-io`
//! - `net.send` -> one checked request per redirect hop: granted host, not a Zinc or Zotero port,
//!   resolved addresses verified and pinned
//! - `clipboard.*`, `shell.open-url`, `secrets.*` (sealed by [`crate::plugin_secrets`]), `l10n.*`

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Display;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use zn_base::schema::{field_for, get_schema};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_base::util::netguard::{
    NetErrorCode, NetResolver, ParsedUrl, SystemResolver, normalize_host, resolve_addresses,
    resolve_public,
};
use zn_cite_runtime::{
    CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, resolve_style_xml, search_styles,
};
use zn_connector::references::sources::parse_iso_ms;
use zn_db::db::annotations::upsert_annotations;
use zn_db::db::attachments::{
    content_rank, get_attachment_with_base, pick_primary, require_attachment,
};
use zn_db::db::collections::list_collections;
use zn_db::db::items::{ExtraFilter, ListOptions, format_creator_initials, list_items};
use zn_db::db::keys::{format_iso_utc, generate_key, in_tx, is_valid_key, now_iso};
use zn_db::db::libraries::{
    LibraryType, USER_LIBRARY, assert_item_writable, get_library, library_of_collection,
    library_of_item, list_libraries,
};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{NativeFs, own_storage_dir};
use zn_ops::changes::{BatchChange, BatchError, BatchOptions, BatchResult, run_batch_with_fs};
use zn_ops::import::ImportFormat;
use zn_plugin_sup::{
    Grants, PluginManifest, evaluate_permission_check, is_known_capability, match_net_host,
};
use zn_search::search::fts::{SearchOpts, index_item, search_items};

use crate::io_bridge::{Hop, export_items, send_pinned};
use crate::plugin_secrets;
use crate::sandbox::{
    ComponentImportError, MAX_COMPONENT_BYTES_LIST, base64_decode, base64_encode,
};

/// Ports always refused to plugin HTTP calls (Zinc/Zotero local connector & API listeners).
pub const FORBIDDEN_PLUGIN_PORTS: &[u16] = &[23119, 23120];

/// Extended host-bridge capability aliases accepted alongside the canonical `manifest.schema.json` IDs.
pub const EXTENDED_HOST_CAPABILITIES: &[&str] = &[
    "attachments.read",
    "fulltext.read",
    "cite.format",
    "translate.run",
    "shell.open",
    "secrets.use",
];

/// Most keys one call may name (`library.wit`: "1000 keys per call at most").
const MAX_KEYS: usize = 1000;
/// Most redirects `net.send` follows (`lifecycle.wit` `redirect-mode::follow`).
const MAX_REDIRECTS: usize = 20;

type HostResult<T = Value> = Result<T, ComponentImportError>;

/// Returns `true` if `cap` is either a canonical `manifest.schema.json` capability ID
/// or one of the extended host-bridge capability IDs.
pub fn is_supported_host_capability(cap: &str) -> bool {
    is_known_capability(cap) || EXTENDED_HOST_CAPABILITIES.contains(&cap)
}

/// Shared host context injected into [`crate::PluginHostRuntime`] so in-process WASM plugin
/// host imports operate against Zinc's live database, citation runtime, attachments and
/// per-plugin secrets store.
#[derive(Clone)]
pub struct PluginHostContext {
    /// Optional path to the active SQLite library DB. When `None` (or `":memory:"`),
    /// operations fall back safely to an isolated in-memory `RusqliteBackend`.
    pub db_path: Option<PathBuf>,
    /// Shared citation formatting & citekey runtime.
    pub cite_runtime: Arc<CiteRuntime>,
    /// Optional base directory for resolving `attachments:<rel>` paths.
    pub attachments_base_dir: Option<PathBuf>,
    /// Optional directory for per-plugin secret files (`<secrets_dir>/<plugin_id>.json`).
    pub secrets_dir: Option<PathBuf>,
    /// Active UI locale tag (default `"en-US"`).
    pub locale: Arc<Mutex<String>>,
    /// Persistent in-memory SQLite fallback when `db_path` is `None` or `":memory:"`.
    memory_db: Arc<Mutex<Option<RusqliteBackend>>>,
    /// In-memory fallback secret store when no `secrets_dir` is configured.
    memory_secrets: Arc<Mutex<BTreeMap<String, BTreeMap<String, String>>>>,
    /// Optional override for `shell.open-url` (used in tests or custom host launchers).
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

    /// Replaces the custom `shell.open-url` handler (e.g. to capture URLs in tests).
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
        if let Some(path) = &self.db_path {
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
            return plugin_secrets::load(d, plugin_id);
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
            return plugin_secrets::save(d, plugin_id, map).map_err(secret_error);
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
    let reply = match short_iface {
        "library" => handle_library(ctx, meta, kebab_func, args),
        "attachments" => handle_attachments(ctx, meta, kebab_func, args),
        "fulltext" => handle_fulltext(ctx, meta, kebab_func, args),
        "schema" => handle_schema(kebab_func),
        "cite" => handle_cite(ctx, meta, kebab_func, args),
        "translate" => handle_translate(ctx, meta, kebab_func, args),
        "annotations" => handle_annotations(ctx, meta, kebab_func, args),
        "net" => handle_net(meta, kebab_func, args),
        "clipboard" => handle_clipboard(meta, kebab_func),
        "shell" => handle_shell(ctx, meta, kebab_func, args),
        "secrets" => handle_secrets(ctx, meta, kebab_func, args),
        "l10n" => handle_l10n(ctx, meta, kebab_func, args),
        _ => return Ok(None),
    };
    reply.map(Some)
}

// ============================================================================
// Capability Enforcement, Errors, Arguments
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
        zn_base::error::CoreError::Http { status, message, .. } => status_error(status, message),
        other => internal(other),
    }
}

fn status_error(status: u16, message: String) -> ComponentImportError {
    match status {
        400 => ComponentImportError::invalid_argument(message),
        403 => ComponentImportError::wit("read-only", message),
        404 => ComponentImportError::not_found(message),
        409 => ComponentImportError::wit("conflict", message),
        _ => ComponentImportError::wit("internal", message),
    }
}

fn internal(error: impl Display) -> ComponentImportError {
    ComponentImportError::wit("internal", error.to_string())
}

fn invalid(message: impl Into<String>) -> ComponentImportError {
    ComponentImportError::invalid_argument(message)
}

fn unavailable(what: impl Display) -> ComponentImportError {
    ComponentImportError::unavailable(format!("{what} is not available in this version of Zinc"))
}

fn secret_error(error: plugin_secrets::SecretError) -> ComponentImportError {
    ComponentImportError::wit(error.tag(), error.to_string())
}

static NULL: Value = Value::Null;

fn arg(args: &[Value], index: usize) -> &Value {
    args.get(index).unwrap_or(&NULL)
}

fn field<'a>(record: &'a Value, name: &str) -> &'a Value {
    record.get(name).unwrap_or(&NULL)
}

fn string<'a>(value: &'a Value, what: &str) -> HostResult<&'a str> {
    value
        .as_str()
        .ok_or_else(|| invalid(format!("{what} must be a string")))
}

fn opt_string<'a>(value: &'a Value, what: &str) -> HostResult<Option<&'a str>> {
    if value.is_null() {
        Ok(None)
    } else {
        string(value, what).map(Some)
    }
}

fn list<'a>(value: &'a Value, what: &str) -> HostResult<&'a [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(format!("{what} must be a list")))
}

fn strings(value: &Value, what: &str) -> HostResult<Vec<String>> {
    list(value, what)?
        .iter()
        .map(|v| string(v, what).map(str::to_owned))
        .collect()
}

/// A list of at most [`MAX_KEYS`] keys.
fn keys_arg(value: &Value) -> HostResult<Vec<String>> {
    let keys = strings(value, "keys")?;
    if keys.len() > MAX_KEYS {
        return Err(ComponentImportError::limit_exceeded(format!(
            "at most {MAX_KEYS} keys per call"
        )));
    }
    Ok(keys)
}

fn boolean(value: &Value, what: &str) -> HostResult<bool> {
    value
        .as_bool()
        .ok_or_else(|| invalid(format!("{what} must be a bool")))
}

/// A WIT integer: a JSON number, or `{"$big": "..."}` for the 64-bit types.
fn unsigned(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.get("$big")?.as_str()?.parse().ok())
}

fn uint(value: &Value, what: &str) -> HostResult<u64> {
    unsigned(value).ok_or_else(|| invalid(format!("{what} must be an unsigned integer")))
}

/// `option<library-id>`.
fn opt_library(value: &Value) -> HostResult<Option<i64>> {
    if value.is_null() {
        return Ok(None);
    }
    let id = uint(value, "library")?;
    i64::try_from(id)
        .map(Some)
        .map_err(|_| invalid("library is out of range"))
}

fn variant<'a>(value: &'a Value, what: &str) -> HostResult<(&'a str, &'a Value)> {
    Ok((string(field(value, "tag"), what)?, field(value, "val")))
}

fn bytes_value(data: &[u8]) -> Value {
    json!({ "$bytes": base64_encode(data) })
}

fn bytes_arg(value: &Value) -> HostResult<Vec<u8>> {
    if let Some(encoded) = value.get("$bytes").and_then(Value::as_str) {
        return base64_decode(encoded).map_err(|e| invalid(e.to_string()));
    }
    list(value, "bytes")?
        .iter()
        .map(|b| {
            unsigned(b)
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| invalid("a byte must be 0 to 255"))
        })
        .collect()
}

/// A `json` argument that must hold a JSON object.
fn json_object(value: &Value, what: &str) -> HostResult<Map<String, Value>> {
    serde_json::from_str(string(value, what)?)
        .map_err(|_| invalid(format!("{what} must be a JSON object")))
}

fn sql(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

fn rows(db: &dyn SqlBackend, query: &str, params: &[SqlValue]) -> HostResult<Vec<SqlRow>> {
    db.query_rows(query, params).map_err(core_err_to_import_err)
}

fn base_dir(ctx: &PluginHostContext) -> Option<String> {
    ctx.attachments_base_dir
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Brings the search index up to date after a committed write.
fn reindex(db: &dyn SqlBackend, key: &str) {
    if let Err(err) = index_item(db, key) {
        log::warn!("could not update the search index for {key}: {err}");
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
) -> HostResult {
    match func {
        "apply" => library_apply(ctx, meta, args),
        "new-keys" => {
            let count = uint(arg(args, 0), "count")?.min(MAX_KEYS as u64) as usize;
            ctx.with_db(false, |db| new_keys(db, count))
        }
        // No result type, so this cannot report an error: no search conditions are supported.
        "list-search-conditions" => Ok(json!([])),
        "list-libraries" | "query-items" | "query-keys" | "count-items" | "get-items"
        | "get-summaries" | "get-children" | "list-collections" | "get-collection-items"
        | "list-tags" => {
            require_any_cap(meta.grants, &["library.read"])?;
            let paths = require_any_cap(meta.grants, &["library.files.paths"]).is_ok();
            let base = base_dir(ctx);
            ctx.with_db(false, |db| {
                read_library(db, func, args, base.as_deref(), paths)
            })
        }
        other => Err(unavailable(format_args!("library.{other}"))),
    }
}

fn read_library(
    db: &dyn SqlBackend,
    func: &str,
    args: &[Value],
    base: Option<&str>,
    paths: bool,
) -> HostResult {
    match func {
        "list-libraries" => {
            let libraries = list_libraries(db, false).map_err(core_err_to_import_err)?;
            Ok(Value::Array(
                libraries
                    .into_iter()
                    .map(|l| {
                        json!({
                            "id": l.id,
                            "kind": if matches!(l.library_type, LibraryType::Group) { "group" } else { "user" },
                            "groupId": l.group_id,
                            "name": l.name,
                            "editable": l.editable,
                            "filesEditable": l.files_editable,
                        })
                    })
                    .collect(),
            ))
        }
        "query-items" => {
            let query = parse_item_query(db, arg(args, 0))?;
            let found = list_items(db, &query.opts).map_err(core_err_to_import_err)?;
            let keys: Vec<String> = found.items.into_iter().map(|i| i.key).collect();
            let items: Vec<Value> = summaries(db, &keys, &query.fields, query.expand)?
                .into_iter()
                .flatten()
                .collect();
            Ok(json!({ "total": found.total, "items": items }))
        }
        "query-keys" => {
            let query = parse_item_query(db, arg(args, 0))?;
            let found = list_items(db, &query.opts).map_err(core_err_to_import_err)?;
            Ok(Value::Array(
                found.items.into_iter().map(|i| Value::String(i.key)).collect(),
            ))
        }
        "count-items" => {
            let mut opts = parse_item_query(db, arg(args, 0))?.opts;
            opts.limit = Some(1);
            opts.offset = None;
            let found = list_items(db, &opts).map_err(core_err_to_import_err)?;
            Ok(json!(found.total))
        }
        "get-items" => {
            let keys = keys_arg(arg(args, 0))?;
            let options = arg(args, 1);
            let children = boolean(field(options, "includeChildren"), "include-children")?;
            let trashed = boolean(field(options, "includeTrashed"), "include-trashed")?;
            let mut out = Vec::with_capacity(keys.len());
            for key in &keys {
                let item = match item_json(db, key, base, paths)? {
                    Some((mut data, deleted)) if trashed || !deleted => {
                        if children {
                            let mut nested = Vec::new();
                            for child in child_keys(db, key, trashed)? {
                                if let Some((data, _)) = item_json(db, &child, base, paths)? {
                                    nested.push(Value::Object(data));
                                }
                            }
                            if !nested.is_empty() {
                                data.insert("children".to_owned(), Value::Array(nested));
                            }
                        }
                        Value::String(Value::Object(data).to_string())
                    }
                    _ => Value::Null,
                };
                out.push(item);
            }
            Ok(Value::Array(out))
        }
        "get-summaries" => {
            let keys = keys_arg(arg(args, 0))?;
            let fields = strings(arg(args, 1), "fields")?;
            let trashed = boolean(arg(args, 3), "include-trashed")?;
            let found = summaries(db, &keys, &fields, Expand::of(arg(args, 2)))?;
            Ok(Value::Array(
                found
                    .into_iter()
                    .map(|s| {
                        s.filter(|s| trashed || s["inTrash"] == false)
                            .unwrap_or(Value::Null)
                    })
                    .collect(),
            ))
        }
        "get-children" => {
            let key = string(arg(args, 0), "key")?;
            let trashed = boolean(arg(args, 1), "include-trashed")?;
            if library_of_item(db, key).map_err(core_err_to_import_err)?.is_none() {
                return Err(ComponentImportError::not_found(format!("item {key}")));
            }
            let keys = child_keys(db, key, trashed)?;
            let found = summaries(db, &keys, &[], Expand::default())?;
            Ok(Value::Array(found.into_iter().flatten().collect()))
        }
        "list-collections" => {
            let library = opt_library(arg(args, 0))?.unwrap_or(USER_LIBRARY);
            let versions: HashMap<String, i64> = rows(db, "SELECT key, version FROM collections", &[])?
                .iter()
                .filter_map(|r| Some((r.get_str("key")?.to_owned(), r.get_i64("version")?)))
                .collect();
            let collections = list_collections(db, library).map_err(core_err_to_import_err)?;
            Ok(Value::Array(
                collections
                    .into_iter()
                    .map(|c| {
                        json!({
                            "key": c.key,
                            "library": library,
                            "name": c.name,
                            "parent": c.parent_key,
                            "itemCount": c.item_count,
                            "version": versions.get(&c.key).copied().unwrap_or(0),
                        })
                    })
                    .collect(),
            ))
        }
        "get-collection-items" => {
            let key = string(arg(args, 0), "key")?;
            let recursive = boolean(arg(args, 1), "recursive")?;
            let keys = collection_item_keys(db, key, recursive)?;
            Ok(json!(keys))
        }
        "list-tags" => {
            let library = opt_library(arg(args, 0))?.unwrap_or(USER_LIBRARY);
            if !arg(args, 1).is_null() {
                return Err(unavailable("listing the tags of a query"));
            }
            let tags = rows(
                db,
                "SELECT t.tag, min(t.type) AS type, count(*) AS n FROM item_tags t JOIN items i ON i.key = t.item_key
                 WHERE i.deleted = 0 AND i.library_id = ? GROUP BY t.tag ORDER BY t.tag COLLATE NOCASE",
                &[SqlValue::Integer(library)],
            )?;
            Ok(Value::Array(
                tags.iter()
                    .map(|r| {
                        json!({
                            "name": r.get_str("tag").unwrap_or(""),
                            "kind": tag_kind(r.get_i64("type")),
                            "count": r.get_i64("n").unwrap_or(0),
                        })
                    })
                    .collect(),
            ))
        }
        other => Err(unavailable(format_args!("library.{other}"))),
    }
}

fn tag_kind(zotero_type: Option<i64>) -> &'static str {
    if zotero_type == Some(1) {
        "automatic"
    } else {
        "manual"
    }
}

fn new_keys(db: &dyn SqlBackend, count: usize) -> HostResult {
    let mut keys = BTreeSet::new();
    while keys.len() < count {
        let key = generate_key();
        let taken = rows(
            db,
            "SELECT 1 FROM items WHERE key = ?1 UNION ALL SELECT 1 FROM collections WHERE key = ?1
             UNION ALL SELECT 1 FROM saved_searches WHERE key = ?1 UNION ALL SELECT 1 FROM annotations WHERE key = ?1",
            &[sql(&key)],
        )?;
        if taken.is_empty() {
            keys.insert(key);
        }
    }
    Ok(json!(keys))
}

struct ItemQuery {
    opts: ListOptions,
    fields: Vec<String>,
    expand: Expand,
}

/// The `item-include` flags.
#[derive(Clone, Copy, Default)]
struct Expand {
    creators: bool,
    tags: bool,
    collections: bool,
}

impl Expand {
    fn of(flags: &Value) -> Self {
        let set = |name: &str| field(flags, name).as_bool() == Some(true);
        Self {
            creators: set("creators"),
            tags: set("tags"),
            collections: set("collections"),
        }
    }
}

fn parse_item_query(db: &dyn SqlBackend, query: &Value) -> HostResult<ItemQuery> {
    let mut library = opt_library(field(query, "library"))?;
    let mut opts = ListOptions::default();
    let (scope, val) = variant(field(query, "scope"), "scope")?;
    match scope {
        "all" => {}
        "collection" => {
            let key = string(field(val, "key"), "scope.key")?;
            let own = library_of_collection(db, key)
                .map_err(core_err_to_import_err)?
                .ok_or_else(|| ComponentImportError::not_found(format!("collection {key}")))?;
            library = library.or(Some(own));
            if boolean(field(val, "recursive"), "scope.recursive")? {
                opts.extra_filter = Some(ExtraFilter {
                    sql: "EXISTS (SELECT 1 FROM collection_items ci WHERE ci.item_key = i.key AND ci.collection_key IN (
                          WITH RECURSIVE d(key) AS (SELECT ? UNION ALL SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key)
                          SELECT key FROM d))"
                        .to_owned(),
                    params: vec![sql(key)],
                    include_trash: false,
                });
            } else {
                opts.collection = Some(key.to_owned());
            }
        }
        "unfiled" => opts.unfiled = true,
        "trash" => opts.trash = true,
        "publications" => opts.publications = true,
        "saved-search" => return Err(unavailable("a saved-search scope")),
        "children-of" => {
            return Err(unavailable("a children-of scope (use library.get-children)"));
        }
        other => return Err(invalid(format!("unknown scope {other}"))),
    }
    opts.library = Some(library.unwrap_or(USER_LIBRARY));

    if let Some(text) = opt_string(field(query, "text"), "text")?.filter(|t| !t.is_empty()) {
        opts.q = Some(text.to_owned());
        opts.qmode = Some(
            match string(field(query, "textMode"), "text-mode")? {
                "title-creator-year" => "titleCreatorYear",
                "fields" => "fields",
                "everything" => "everything",
                other => return Err(invalid(format!("unknown text-mode {other}"))),
            }
            .to_owned(),
        );
    }
    let tags = strings(field(query, "tags"), "tags")?;
    if !tags.is_empty() {
        opts.tags = Some(tags);
    }
    if !field(query, "search").is_null() {
        return Err(unavailable("an advanced search inside a query"));
    }
    let mut then = Vec::new();
    for (i, level) in list(field(query, "sort"), "sort")?.iter().enumerate() {
        let name = string(field(level, "field"), "sort.field")?;
        let dir = if boolean(field(level, "ascending"), "sort.ascending")? {
            "asc"
        } else {
            "desc"
        };
        if i == 0 {
            opts.sort = Some(name.to_owned());
            opts.dir = Some(dir.to_owned());
        } else {
            then.push(format!("{name}:{dir}"));
        }
    }
    if !then.is_empty() {
        opts.then = Some(then.join(","));
    }
    let limit = uint(field(query, "limit"), "limit")?;
    opts.limit = Some(if limit == 0 { 200 } else { limit.min(1000) as i64 });
    opts.offset = i64::try_from(uint(field(query, "offset"), "offset")?).ok();

    Ok(ItemQuery {
        opts,
        fields: strings(field(query, "fields"), "fields")?,
        expand: Expand::of(field(query, "expand")),
    })
}

/// `item-summary` records for `keys`, in order; a key that is not an item gives `None`.
fn summaries(
    db: &dyn SqlBackend,
    keys: &[String],
    fields: &[String],
    expand: Expand,
) -> HostResult<Vec<Option<Value>>> {
    let unique: BTreeSet<&str> = keys.iter().map(String::as_str).collect();
    let param = [SqlValue::Text(
        serde_json::to_string(&unique).map_err(internal)?,
    )];
    let items = rows(
        db,
        "SELECT i.key, i.library_id, i.item_type, i.title, i.creators_summary, i.year, i.publication,
                i.date_added, i.date_modified, i.parent_key, i.deleted, i.data
         FROM json_each(?) j CROSS JOIN items i ON i.key = j.value WHERE i.item_type <> 'annotation'",
        &param,
    )?;
    let child_rows = rows(
        db,
        "SELECT c.parent_key, c.key, c.item_type, a.link_mode, a.content_type
         FROM json_each(?) j CROSS JOIN items c ON c.parent_key = j.value LEFT JOIN attachments a ON a.item_key = c.key
         WHERE c.deleted = 0 AND c.item_type IN ('attachment', 'note') ORDER BY c.date_added, c.key",
        &param,
    )?;
    let mut children: HashMap<&str, Vec<&SqlRow>> = HashMap::new();
    for row in &child_rows {
        if let Some(parent) = row.get_str("parent_key") {
            children.entry(parent).or_default().push(row);
        }
    }
    let mut tags: HashMap<String, Vec<Value>> = HashMap::new();
    if expand.tags {
        for row in rows(
            db,
            "SELECT t.item_key, t.tag, t.type FROM json_each(?) j JOIN item_tags t ON t.item_key = j.value
             ORDER BY t.tag COLLATE NOCASE",
            &param,
        )? {
            if let (Some(key), Some(tag)) = (row.get_str("item_key"), row.get_str("tag")) {
                tags.entry(key.to_owned())
                    .or_default()
                    .push(json!({ "name": tag, "kind": tag_kind(row.get_i64("type")) }));
            }
        }
    }
    let mut collections: HashMap<String, Vec<String>> = HashMap::new();
    if expand.collections {
        for row in rows(
            db,
            "SELECT c.item_key, c.collection_key FROM json_each(?) j JOIN collection_items c ON c.item_key = j.value
             ORDER BY c.collection_key",
            &param,
        )? {
            if let (Some(key), Some(collection)) =
                (row.get_str("item_key"), row.get_str("collection_key"))
            {
                collections
                    .entry(key.to_owned())
                    .or_default()
                    .push(collection.to_owned());
            }
        }
    }
    let mut citation_keys: HashMap<String, String> = HashMap::new();
    if fields.iter().any(|f| f == "citationKey") {
        for row in rows(
            db,
            "SELECT k.item_key, k.key FROM json_each(?) j JOIN bbt_keys k ON k.item_key = j.value",
            &param,
        )? {
            if let (Some(item), Some(key)) = (row.get_str("item_key"), row.get_str("key")) {
                citation_keys.insert(item.to_owned(), key.to_owned());
            }
        }
    }

    let mut found: HashMap<&str, Value> = HashMap::with_capacity(items.len());
    for row in &items {
        let Some(key) = row.get_str("key") else {
            continue;
        };
        let item_type = row.get_str("item_type").unwrap_or("");
        let data: Map<String, Value> = if fields.is_empty() && !expand.creators {
            Map::new()
        } else {
            serde_json::from_str(row.get_str("data").unwrap_or("{}")).map_err(internal)?
        };
        let kids = children.get(key).map(Vec::as_slice).unwrap_or_default();
        let attachments: Vec<&&SqlRow> = kids
            .iter()
            .filter(|c| c.get_str("item_type") == Some("attachment"))
            .collect();
        let candidates: Vec<(&str, Option<&str>)> = attachments
            .iter()
            .filter(|c| c.get_str("link_mode") != Some("linked_url"))
            .filter_map(|c| Some((c.get_str("key")?, c.get_str("content_type"))))
            .collect();
        let values: Vec<Value> = fields
            .iter()
            .map(|name| {
                let value = field_value(&data, item_type, name).or_else(|| {
                    (name == "citationKey")
                        .then(|| citation_keys.get(key).cloned())
                        .flatten()
                });
                json!([name, value])
            })
            .collect();
        let creators: Vec<String> = if expand.creators {
            data.get("creators")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|c| {
                    let part = |name: &str| c.get(name).and_then(Value::as_str);
                    format_creator_initials(part("firstName"), part("lastName"), part("name"))
                })
                .filter(|name| !name.is_empty())
                .collect()
        } else {
            Vec::new()
        };
        found.insert(
            key,
            json!({
                "key": key,
                "library": row.get_i64("library_id").unwrap_or(USER_LIBRARY),
                "itemType": item_type,
                "title": row.get_str("title").unwrap_or(""),
                "creatorsSummary": row.get_str("creators_summary").unwrap_or(""),
                "year": row.get_i64("year"),
                "publication": row.get_str("publication"),
                "dateAdded": row.get_str("date_added").unwrap_or(""),
                "dateModified": row.get_str("date_modified").unwrap_or(""),
                "parentKey": row.get_str("parent_key"),
                "bestAttachment": pick_primary(&candidates).map(|p| p.key),
                "attachmentCount": attachments.len(),
                "noteCount": kids.len() - attachments.len(),
                "inTrash": row.get_i64("deleted").unwrap_or(0) != 0,
                "fields": values,
                "creators": creators,
                "tags": tags.get(key).cloned().unwrap_or_default(),
                "collections": collections.get(key).cloned().unwrap_or_default(),
            }),
        );
    }
    Ok(keys.iter().map(|k| found.get(k.as_str()).cloned()).collect())
}

fn field_value(data: &Map<String, Value>, item_type: &str, name: &str) -> Option<String> {
    let name = field_for(item_type, name).unwrap_or(name);
    match data.get(name)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Zotero Web API item JSON of one item and whether it is in the trash. The attachment's file
/// path is present only with `paths`.
fn item_json(
    db: &dyn SqlBackend,
    key: &str,
    base: Option<&str>,
    paths: bool,
) -> HostResult<Option<(Map<String, Value>, bool)>> {
    let found = rows(
        db,
        "SELECT data, item_type, version, deleted FROM items WHERE key = ?",
        &[sql(key)],
    )?;
    let item_type = found.first().and_then(|r| r.get_str("item_type"));
    let annotation = item_type == Some("annotation")
        || (found.is_empty()
            && !rows(db, "SELECT 1 FROM annotations WHERE key = ?", &[sql(key)])?.is_empty());
    if annotation {
        return Err(invalid(format!("{key} is an annotation: use annotations")));
    }
    let Some(row) = found.first() else {
        return Ok(None);
    };
    let mut data: Map<String, Value> =
        serde_json::from_str(row.get_str("data").unwrap_or("{}")).map_err(internal)?;
    let deleted = row.get_i64("deleted").unwrap_or(0) != 0;
    data.insert("key".to_owned(), json!(key));
    data.insert("version".to_owned(), json!(row.get_i64("version").unwrap_or(0)));
    if deleted {
        data.insert("deleted".to_owned(), json!(1));
    } else {
        data.remove("deleted");
    }
    data.remove("path");
    if paths && item_type == Some("attachment") {
        let path = get_attachment_with_base(db, key, base)
            .map_err(core_err_to_import_err)?
            .and_then(|a| a.path);
        if let Some(path) = path {
            data.insert("path".to_owned(), Value::String(path));
        }
    }
    Ok(Some((data, deleted)))
}

fn child_keys(db: &dyn SqlBackend, key: &str, trashed: bool) -> HostResult<Vec<String>> {
    Ok(rows(
        db,
        "SELECT key FROM items WHERE parent_key = ?1 AND item_type IN ('attachment', 'note') AND (deleted = 0 OR ?2)
         ORDER BY date_added, key",
        &[sql(key), SqlValue::Integer(i64::from(trashed))],
    )?
    .iter()
    .filter_map(|r| r.get_str("key").map(str::to_owned))
    .collect())
}

fn collection_item_keys(db: &dyn SqlBackend, key: &str, recursive: bool) -> HostResult<Vec<String>> {
    if library_of_collection(db, key)
        .map_err(core_err_to_import_err)?
        .is_none()
    {
        return Err(ComponentImportError::not_found(format!("collection {key}")));
    }
    Ok(rows(
        db,
        "WITH RECURSIVE d(key) AS (
            SELECT ?1 UNION ALL SELECT c.key FROM collections c JOIN d ON c.parent_key = d.key AND ?2
         )
         SELECT DISTINCT ci.item_key AS k FROM d JOIN collection_items ci ON ci.collection_key = d.key
         JOIN items i ON i.key = ci.item_key WHERE i.deleted = 0 ORDER BY k",
        &[sql(key), SqlValue::Integer(i64::from(recursive))],
    )?
    .iter()
    .filter_map(|r| r.get_str("k").map(str::to_owned))
    .collect())
}

// ---------------------------------------------------------------------------- library.apply

/// `library.apply`. Every failure is a WIT `apply-error`: `{index, error}`.
fn library_apply(ctx: &PluginHostContext, meta: &HostCallMeta<'_>, args: &[Value]) -> HostResult {
    apply_changes(ctx, meta, args).map_err(|(index, error)| match error {
        ComponentImportError::Wit(error) => {
            ComponentImportError::Wit(json!({ "index": index, "error": error }))
        }
        trap => trap,
    })
}

fn apply_changes(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    args: &[Value],
) -> Result<Value, (Option<usize>, ComponentImportError)> {
    require_any_cap(meta.grants, &["library.write"]).map_err(|e| (None, e))?;
    let changes = list(arg(args, 0), "changes").map_err(|e| (None, e))?;
    let mut batch = Vec::with_capacity(changes.len());
    for (index, change) in changes.iter().enumerate() {
        batch.push(batch_change(meta.grants, change).map_err(|e| (Some(index), e))?);
    }
    let skip_notify = field(arg(args, 1), "skipNotify").as_bool() == Some(true);
    ctx.with_db(true, |db| {
        Ok(run_batch(db, ctx, meta.plugin_id, &batch, skip_notify))
    })
    .map_err(|e| (None, e))?
    .map(|result| json!({ "created": result.created, "changed": result.changed }))
    .map_err(|e| (e.index, status_error(e.status, e.message)))
}

fn run_batch(
    db: &dyn SqlBackend,
    ctx: &PluginHostContext,
    plugin_id: &str,
    batch: &[BatchChange],
    skip_notify: bool,
) -> Result<BatchResult, BatchError> {
    let db_path = ctx.db_path.as_ref().map(|p| p.to_string_lossy().into_owned());
    let opts = BatchOptions {
        origin: Some(format!("plugin:{plugin_id}")),
        skip_notify,
        own_storage_dir: own_storage_dir(db_path.as_deref()),
        ..BatchOptions::default()
    };
    run_batch_with_fs(db, Some(&NativeFs), batch, &opts)
}

/// Checks the permission one WIT `change` needs and translates it to the core batch change.
fn batch_change(grants: Option<&Grants>, change: &Value) -> HostResult<BatchChange> {
    let (tag, val) = variant(change, "change")?;
    let need = |capability: &str| require_any_cap(grants, &[capability]);
    // An item's file is only set through the `attachments` calls, which check the path permission.
    let without_path = |object: &Map<String, Value>| {
        if object.contains_key("path") {
            Err(invalid("an item change cannot set a file path"))
        } else {
            Ok(())
        }
    };
    let val = match tag {
        "create-item" => {
            let data = json_object(field(val, "data"), "create-item.data")?;
            without_path(&data)?;
            if data.get("itemType").and_then(Value::as_str) == Some("annotation") {
                return Err(invalid("annotations are created with the annotations interface"));
            }
            json!({ "key": field(val, "key"), "library": field(val, "library"), "data": data })
        }
        "update-item" => {
            let patch = json_object(field(val, "patch"), "update-item.patch")?;
            without_path(&patch)?;
            if patch.contains_key("deleted") {
                need("library.trash")?;
            }
            json!({
                "key": field(val, "key"),
                "patch": patch,
                "expectedModified": field(val, "expectedModified"),
            })
        }
        "trash-items" => {
            need("library.trash")?;
            val.clone()
        }
        "erase-items" => {
            need("library.erase")?;
            val.clone()
        }
        "erase-collection" => {
            need("library.erase")?;
            if field(val, "trashItems").as_bool() == Some(true) {
                need("library.trash")?;
            }
            val.clone()
        }
        "update-collection" => {
            let mut out = Map::new();
            out.insert("key".to_owned(), field(val, "key").clone());
            out.insert("name".to_owned(), field(val, "name").clone());
            // `option<option<collection-key>>`: present means move, `none` inside means top level.
            let parent = field(val, "parent");
            if !parent.is_null() {
                out.insert("parentKey".to_owned(), field(parent, "val").clone());
            }
            Value::Object(out)
        }
        "restore-items" | "add-to-collection" | "remove-from-collection" | "add-tags"
        | "remove-tags" | "add-related" | "remove-related" | "add-to-publications"
        | "remove-from-publications" | "create-collection" => val.clone(),
        "create-saved-search" | "update-saved-search" | "erase-saved-search" => {
            return Err(unavailable("changing saved searches"));
        }
        other => return Err(invalid(format!("unknown change {other}"))),
    };
    Ok(BatchChange {
        tag: tag.to_owned(),
        val,
    })
}

// ============================================================================
// 2. attachments.*
// ============================================================================

fn handle_attachments(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> HostResult {
    let base = base_dir(ctx);
    let base = base.as_deref();
    match func {
        "get-info" | "best-attachment" | "best-attachments" => {
            require_any_cap(
                meta.grants,
                &["library.read", "library.files.read", "attachments.read"],
            )?;
            let paths = require_any_cap(meta.grants, &["library.files.paths"]).is_ok();
            ctx.with_db(false, |db| match func {
                "get-info" => {
                    let keys = keys_arg(arg(args, 0))?;
                    let mut out = Vec::with_capacity(keys.len());
                    for key in &keys {
                        out.push(attachment_info(db, key, base, paths)?);
                    }
                    Ok(Value::Array(out))
                }
                _ => {
                    let item = string(arg(args, 0), "item")?;
                    let ranked = attachments_by_rank(db, item)?;
                    if func == "best-attachment" {
                        let best = ranked.into_iter().next().filter(|(rank, _)| *rank < 99);
                        Ok(json!(best.map(|(_, key)| key)))
                    } else {
                        Ok(json!(ranked.into_iter().map(|(_, key)| key).collect::<Vec<_>>()))
                    }
                }
            })
        }
        "read-file" | "read-file-all" => {
            require_any_cap(meta.grants, &["library.files.read"])?;
            let key = string(arg(args, 0), "key")?;
            let path = ctx.with_db(false, |db| {
                get_attachment_with_base(db, key, base)
                    .map_err(core_err_to_import_err)?
                    .and_then(|a| a.path)
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| ComponentImportError::not_found(format!("no file for {key}")))
            })?;
            let file_error = |e: std::io::Error| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    ComponentImportError::not_found("the attachment file is missing")
                }
                _ => internal(e),
            };
            let mut file = fs::File::open(&path).map_err(file_error)?;
            let mut data = Vec::new();
            if func == "read-file" {
                let offset = uint(arg(args, 1), "offset")?;
                let length = uint(arg(args, 2), "length")?.min(8 << 20);
                file.seek(SeekFrom::Start(offset)).map_err(file_error)?;
                file.take(length).read_to_end(&mut data).map_err(file_error)?;
            } else {
                let max = uint(arg(args, 1), "max-bytes")?.min(MAX_COMPONENT_BYTES_LIST as u64);
                file.take(max + 1)
                    .read_to_end(&mut data)
                    .map_err(file_error)?;
                if data.len() as u64 > max {
                    return Err(ComponentImportError::limit_exceeded(format!(
                        "the file is larger than {max} bytes"
                    )));
                }
            }
            Ok(bytes_value(&data))
        }
        other => Err(unavailable(format_args!("attachments.{other}"))),
    }
}

fn attachment_info(
    db: &dyn SqlBackend,
    key: &str,
    base: Option<&str>,
    paths: bool,
) -> HostResult {
    let found = rows(
        db,
        "SELECT parent_key, data FROM items WHERE key = ? AND item_type = 'attachment'",
        &[sql(key)],
    )?;
    let Some(row) = found.first() else {
        return Ok(Value::Null);
    };
    let Some(att) = get_attachment_with_base(db, key, base).map_err(core_err_to_import_err)? else {
        return Ok(Value::Null);
    };
    let data: Value =
        serde_json::from_str(row.get_str("data").unwrap_or("{}")).map_err(internal)?;
    let link_mode = match att.link_mode.as_str() {
        "imported_file" => "imported-file",
        "imported_url" => "imported-url",
        "linked_file" => "linked-file",
        "embedded_image" => "embedded-image",
        _ => "linked-url",
    };
    let path = att.path.filter(|p| !p.is_empty());
    let metadata = path
        .as_deref()
        .and_then(|p| fs::metadata(p).ok())
        .filter(fs::Metadata::is_file);
    let filename = data.get("filename").and_then(Value::as_str).map(str::to_owned).or_else(|| {
        let name = Path::new(path.as_deref()?).file_name()?;
        Some(name.to_string_lossy().into_owned())
    });
    Ok(json!({
        "key": key,
        "parent": row.get_str("parent_key"),
        "linkMode": link_mode,
        "contentType": att.content_type,
        "charset": data.get("charset").and_then(Value::as_str).filter(|s| !s.is_empty()),
        "filename": filename,
        "url": att.url,
        "fileExists": (link_mode != "linked-url").then_some(metadata.is_some()),
        "size": metadata.map(|m| m.len()),
        "path": path.filter(|_| paths),
        "lastRead": null,
    }))
}

/// `(content rank, key)` of an item's attachments that are files, best first.
fn attachments_by_rank(db: &dyn SqlBackend, item: &str) -> HostResult<Vec<(u8, String)>> {
    if library_of_item(db, item)
        .map_err(core_err_to_import_err)?
        .is_none()
    {
        return Err(ComponentImportError::not_found(format!("item {item}")));
    }
    let mut ranked: Vec<(u8, String)> = rows(
        db,
        "SELECT c.key, a.content_type FROM items c JOIN attachments a ON a.item_key = c.key
         WHERE c.parent_key = ? AND c.deleted = 0 AND a.link_mode <> 'linked_url' ORDER BY c.date_added, c.key",
        &[sql(item)],
    )?
    .iter()
    .filter_map(|r| {
        Some((
            content_rank(r.get_str("content_type")),
            r.get_str("key")?.to_owned(),
        ))
    })
    .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    Ok(ranked)
}

// ============================================================================
// 3. fulltext.*
// ============================================================================

fn handle_fulltext(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> HostResult {
    match func {
        "get-content" | "get-index-state" | "search" => {
            require_any_cap(meta.grants, &["library.fulltext.read", "fulltext.read"])?;
            ctx.with_db(false, |db| read_fulltext(db, func, args))
        }
        "set-content" => {
            require_any_cap(meta.grants, &["library.fulltext.write"])?;
            let key = string(arg(args, 0), "attachment")?;
            let content = string(arg(args, 1), "text")?;
            ctx.with_db(true, |db| {
                require_attachment(db, key).map_err(core_err_to_import_err)?;
                assert_item_writable(db, key).map_err(core_err_to_import_err)?;
                db.execute(
                    "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'plugin', ?)
                     ON CONFLICT(attachment_key) DO UPDATE SET content = excluded.content, source = excluded.source,
                     indexed_at = excluded.indexed_at",
                    &[sql(key), sql(content), SqlValue::Text(now_iso())],
                )
                .map_err(core_err_to_import_err)?;
                reindex(db, key);
                Ok(Value::Null)
            })
        }
        other => Err(unavailable(format_args!("fulltext.{other}"))),
    }
}

fn read_fulltext(db: &dyn SqlBackend, func: &str, args: &[Value]) -> HostResult {
    match func {
        "get-content" => {
            let key = string(arg(args, 0), "attachment")?;
            let found = rows(
                db,
                "SELECT content, source, indexed_at FROM fulltext WHERE attachment_key = ?",
                &[sql(key)],
            )?;
            Ok(found.first().map_or(Value::Null, |row| {
                json!({
                    "text": row.get_str("content").unwrap_or(""),
                    "source": row.get_str("source").unwrap_or(""),
                    "indexedAt": row.get_str("indexed_at").unwrap_or(""),
                })
            }))
        }
        "get-index-state" => {
            let mut states = Vec::new();
            for key in keys_arg(arg(args, 0))? {
                let found = rows(
                    db,
                    "SELECT EXISTS (SELECT 1 FROM fulltext f WHERE f.attachment_key = i.key AND f.content <> '') AS indexed
                     FROM items i WHERE i.key = ? AND i.item_type = 'attachment'",
                    &[sql(&key)],
                )?;
                states.push(match found.first().and_then(|r| r.get_i64("indexed")) {
                    None => "unavailable",
                    Some(0) => "unindexed",
                    Some(_) => "indexed",
                });
            }
            Ok(json!(states))
        }
        _ => {
            let text = string(arg(args, 0), "text")?;
            let limit = uint(arg(args, 2), "limit")?;
            let opts = SearchOpts {
                library: opt_library(arg(args, 1))?,
                limit: Some(if limit == 0 { 20 } else { limit.min(200) as i64 }),
                offset: i64::try_from(uint(arg(args, 3), "offset")?).ok(),
            };
            let found = search_items(db, text, opts).map_err(core_err_to_import_err)?;
            Ok(Value::Array(
                found
                    .hits
                    .into_iter()
                    .map(|h| json!({ "key": h.key, "snippet": h.snippet, "matchedIn": h.matched_in }))
                    .collect(),
            ))
        }
    }
}

// ============================================================================
// 4. schema.* (free, read-only Zinc/Zotero schema metadata)
// ============================================================================

fn handle_schema(func: &str) -> HostResult {
    if func != "get-schema" {
        return Err(unavailable(format_args!("schema.{func}")));
    }
    let schema = get_schema();
    let item_types: Vec<Value> = schema
        .item_types
        .iter()
        .map(|t| {
            let fields: Vec<Value> = t
                .fields
                .iter()
                .map(|f| {
                    let base = f.base_field.as_deref().unwrap_or(&f.field);
                    let multiline = matches!(f.field.as_str(), "abstractNote" | "extra");
                    json!({
                        "name": f.field,
                        "label": f.label,
                        "baseField": f.base_field,
                        "isDate": base == "date" || matches!(f.field.as_str(), "accessDate" | "filingDate" | "priorityDate"),
                        "isLong": multiline,
                        "isMultiline": multiline,
                    })
                })
                .collect();
            let creator_types: Vec<Value> = t
                .creator_types
                .iter()
                .map(|c| json!({ "name": c.creator_type, "label": c.label, "primary": c.primary }))
                .collect();
            json!({
                "name": t.item_type,
                "label": t.label,
                "fields": fields,
                "creatorTypes": creator_types,
            })
        })
        .collect();
    Ok(json!({ "version": schema.version, "itemTypes": item_types }))
}

// ============================================================================
// 5. cite.*
// ============================================================================

fn handle_cite(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> HostResult {
    let need = || {
        require_any_cap(
            meta.grants,
            &["library.cite", "library.cite.styles", "cite.format"],
        )
    };
    match func {
        "list-styles" => {
            need()?;
            let query = string(arg(args, 0), "query")?;
            let limit = uint(arg(args, 2), "limit")?;
            let offset = uint(arg(args, 3), "offset")?;
            let found = search_styles(query, None);
            let styles: Vec<Value> = found
                .iter()
                .skip(offset as usize)
                .take(if limit == 0 { 50 } else { limit.min(500) as usize })
                .map(|s| {
                    json!({
                        "id": s.id,
                        "title": s.title,
                        "titleShort": null,
                        "class": s.category,
                        "dependent": false,
                        "installed": true,
                    })
                })
                .collect();
            Ok(json!({ "total": found.len(), "styles": styles }))
        }
        "get-style-xml" => {
            need()?;
            Ok(json!(resolve_style_xml(string(arg(args, 0), "id")?)))
        }
        "format" => {
            require_any_cap(meta.grants, &["library.cite", "cite.format"])?;
            cite_format(ctx, arg(args, 0))
        }
        other => Err(unavailable(format_args!("cite.{other}"))),
    }
}

fn cite_format(ctx: &PluginHostContext, request: &Value) -> HostResult {
    let mut wanted = Vec::new();
    for item in list(field(request, "items"), "items")? {
        let extras = ["label", "locator", "prefix", "suffix"]
            .iter()
            .any(|name| !field(item, name).is_null())
            || ["suppressAuthor", "authorOnly"]
                .iter()
                .any(|name| field(item, name).as_bool() == Some(true));
        if extras {
            return Err(unavailable("page numbers, prefixes and suffixes in plugin citations"));
        }
        wanted.push(string(field(item, "key"), "items.key")?.to_owned());
    }
    if !field(request, "locale").is_null() {
        return Err(unavailable("choosing the citation language"));
    }
    let style = opt_string(field(request, "style"), "style")?
        .ok_or_else(|| unavailable("the Quick Copy style (name a style)"))?;
    let bibliography = match string(field(request, "mode"), "mode")? {
        "bibliography" => true,
        "citation" => false,
        other => return Err(invalid(format!("unknown mode {other}"))),
    };
    let formats = field(request, "formats");
    let asked = |name: &str| field(formats, name).as_bool() == Some(true);
    if asked("rtf") || asked("noteCitation") {
        return Err(unavailable("RTF and note-citation output"));
    }

    let (keys, items) = ctx.with_db(false, |db| {
        let mut keys: Vec<String> = Vec::new();
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for key in &wanted {
            // A child stands for its parent.
            let found = rows(
                db,
                "SELECT p.key, p.data FROM items i JOIN items p ON p.key = COALESCE(i.parent_key, i.key) WHERE i.key = ?",
                &[sql(key)],
            )?;
            let Some(row) = found.first() else {
                continue;
            };
            let Some(key) = row.get_str("key").map(str::to_owned) else {
                continue;
            };
            if seen.insert(key.clone()) {
                let data: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))
                    .map_err(internal)?;
                items.push(data);
                keys.push(key);
            }
        }
        Ok((keys, items))
    })?;

    let render = |format: CiteOutputFormat| -> HostResult<String> {
        let formatted = ctx
            .cite_runtime
            .format_items(CiteRuntimeEngine::CiteprocJs, style, &items, format)
            .map_err(|e| internal(format_args!("cite.format failed: {e}")))?;
        Ok(if bibliography {
            formatted.bibliography
        } else {
            formatted.citation
        })
    };
    let html = asked("html")
        .then(|| render(CiteOutputFormat::Html))
        .transpose()?;
    let text = asked("text")
        .then(|| render(CiteOutputFormat::Text))
        .transpose()?;
    Ok(json!({ "html": html, "text": text, "rtf": null, "noteCitation": null, "keys": keys }))
}

// ============================================================================
// 6. translate.*
// ============================================================================

/// A built-in import/export format, under the id of the Zotero translator it stands in for.
struct Translator {
    id: &'static str,
    label: &'static str,
    extension: &'static str,
    content_type: &'static str,
    export: Option<&'static str>,
    import: Option<ImportFormat>,
}

const fn translator(
    id: &'static str,
    label: &'static str,
    extension: &'static str,
    content_type: &'static str,
    export: Option<&'static str>,
    import: Option<ImportFormat>,
) -> Translator {
    Translator {
        id,
        label,
        extension,
        content_type,
        export,
        import,
    }
}

const TRANSLATORS: &[Translator] = &[
    translator("9cb70025-a888-4a29-a210-93ec52da40d4", "BibTeX", "bib", "application/x-bibtex", Some("bibtex"), Some(ImportFormat::Bibtex)),
    translator("b6e39b57-8942-4d11-8259-342c46ce395f", "BibLaTeX", "bib", "application/x-bibtex", Some("biblatex"), None),
    translator("32d59d2d-b65a-4da4-b0a3-bdd3cfb979e7", "RIS", "ris", "application/x-research-info-systems", Some("ris"), Some(ImportFormat::Ris)),
    translator("bc03b4fe-436d-4a1f-ba59-de4d2d7a63f7", "CSL JSON", "json", "application/vnd.citationstyles.csl+json", Some("csljson"), Some(ImportFormat::Csljson)),
    translator("25f4c5e2-d790-4daa-a667-797619c7e2f2", "CSV", "csv", "text/csv", Some("csv"), Some(ImportFormat::Csv)),
    translator("0e2235e7-babf-413c-9acf-f27cce5f059c", "MODS", "xml", "application/mods+xml", Some("mods"), Some(ImportFormat::Mods)),
    translator("eb7059a4-35ec-4961-a915-3cf58eb9784b", "Endnote XML", "xml", "application/xml", Some("endnote"), Some(ImportFormat::EndnoteXml)),
    translator("14763d24-8ba0-45df-8f52-b8d1108e7ac9", "Zotero RDF", "rdf", "application/rdf+xml", Some("rdf"), None),
    translator("5e3ad958-ac79-463d-812b-a86a9235c28f", "RDF", "rdf", "application/rdf+xml", None, Some(ImportFormat::Rdf)),
    translator("9ec64cfd-bea7-472a-9557-493c0c26b0fb", "MEDLINE/nbib", "txt", "text/plain", None, Some(ImportFormat::PubmedNbib)),
    translator("881f60f2-0802-411a-9228-ce5f47b64c7d", "Refer/BibIX", "txt", "text/plain", None, Some(ImportFormat::Enw)),
];

fn handle_translate(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> HostResult {
    let need = |capabilities: &[&str]| require_any_cap(meta.grants, capabilities);
    match func {
        "list-translators" => {
            need(&["library.translate", "translate.run"])?;
            let kind = string(arg(args, 0), "kind")?;
            Ok(Value::Array(
                TRANSLATORS
                    .iter()
                    .filter(|t| match kind {
                        "importer" => t.import.is_some(),
                        "exporter" => t.export.is_some(),
                        _ => false,
                    })
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "label": t.label,
                            "kind": kind,
                            "extension": t.extension,
                            "priority": 100,
                        })
                    })
                    .collect(),
            ))
        }
        "import-text" => {
            need(&["library.translate", "translate.run"])?;
            need(&["library.write"])?;
            import_text(ctx, meta.plugin_id, arg(args, 0))
        }
        "export-items" => {
            need(&["library.translate", "translate.run"])?;
            // The export holds the items' data, which is what `library.read` protects.
            need(&["library.read"])?;
            export_request(ctx, arg(args, 0))
        }
        other => Err(unavailable(format_args!("translate.{other}"))),
    }
}

fn parse_bibliography(format: ImportFormat, text: &str) -> HostResult {
    let parsed = match format {
        ImportFormat::Bibtex => zn_io::bibtex::parse_bibtex_json(text),
        ImportFormat::Ris => zn_io::ris::parse_ris_json(text),
        ImportFormat::Csljson => zn_io::csljson::parse_csl_json(text),
        ImportFormat::PubmedNbib => zn_io::pubmed::parse_nbib_json(text),
        ImportFormat::EndnoteXml => zn_io::endnote::parse_endnote_xml_json(text),
        ImportFormat::Rdf => zn_io::rdf::parse_zotero_rdf_json(text),
        ImportFormat::Mods => zn_io::mods::parse_mods_json(text),
        ImportFormat::Enw => zn_io::enw::parse_enw_json(text),
        ImportFormat::Csv => zn_io::csv::parse_csv_json(text),
    };
    serde_json::from_str(&parsed).map_err(internal)
}

/// `translate.import-text`. Only the text is read: a file the text names is never opened.
fn import_text(ctx: &PluginHostContext, plugin_id: &str, request: &Value) -> HostResult {
    let text = string(field(request, "text"), "text")?;
    let found = match opt_string(field(request, "translator"), "translator")? {
        Some(id) => TRANSLATORS.iter().find(|t| t.id == id),
        None => ImportFormat::detect(text)
            .and_then(|format| TRANSLATORS.iter().find(|t| t.import == Some(format))),
    };
    let (translator_id, format) = found
        .and_then(|t| Some((t.id, t.import?)))
        .ok_or_else(|| invalid("no import translator for this text"))?;
    let parsed = parse_bibliography(format, text)?;
    let mut errors: Vec<String> = field(&parsed, "errors")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().map(str::to_owned))
        .collect();
    let library = opt_library(field(request, "library"))?;
    let collection = opt_string(field(request, "collection"), "collection")?;
    let new_name = opt_string(field(request, "newCollectionName"), "new-collection-name")?;

    ctx.with_db(true, |db| {
        let library = match (library, collection) {
            (Some(library), _) => library,
            (None, Some(key)) => library_of_collection(db, key)
                .map_err(core_err_to_import_err)?
                .ok_or_else(|| ComponentImportError::not_found(format!("collection {key}")))?,
            (None, None) => USER_LIBRARY,
        };
        let apply = |batch: &[BatchChange]| run_batch(db, ctx, plugin_id, batch, false);
        let change = |tag: &str, val: Value| BatchChange {
            tag: tag.to_owned(),
            val,
        };
        let mut target = collection.map(str::to_owned);
        if let Some(name) = new_name {
            let key = generate_key();
            apply(&[change(
                "create-collection",
                json!({ "key": key, "library": library, "name": name, "parent": collection }),
            )])
            .map_err(|e| status_error(e.status, e.message))?;
            target = Some(key);
        }

        let mut item_keys = Vec::new();
        for item in field(&parsed, "items").as_array().into_iter().flatten() {
            let Some(mut data) = field(item, "data").as_object().cloned() else {
                continue;
            };
            data.remove("path");
            data.remove("collections");
            if let Some(target) = &target {
                data.insert("collections".to_owned(), json!([target]));
            }
            let title = data
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("untitled")
                .to_owned();
            let key = generate_key();
            let mut batch = vec![change(
                "create-item",
                json!({ "key": key, "library": library, "data": data }),
            )];
            for note in field(item, "notes").as_array().into_iter().flatten() {
                batch.push(change(
                    "create-item",
                    json!({ "library": library, "data": { "itemType": "note", "parentItem": key, "note": note } }),
                ));
            }
            for attachment in field(item, "attachments").as_array().into_iter().flatten() {
                let url = field(attachment, "url").as_str().unwrap_or("");
                let is_link = url.starts_with("http://") || url.starts_with("https://");
                if is_link && field(attachment, "path").as_str().is_none_or(str::is_empty) {
                    batch.push(change(
                        "create-item",
                        json!({ "library": library, "data": {
                            "itemType": "attachment", "linkMode": "linked_url", "parentItem": key,
                            "title": field(attachment, "title").as_str().unwrap_or(url), "url": url,
                        } }),
                    ));
                } else {
                    errors.push(format!("{title}: attached files are not imported from plugin text"));
                }
            }
            match apply(&batch) {
                Ok(_) => item_keys.push(key),
                Err(e) => errors.push(format!("{title}: {}", e.message)),
            }
        }
        Ok(json!({
            "created": item_keys.len(),
            "skipped": 0,
            "errors": errors,
            "itemKeys": item_keys,
            "translator": translator_id,
        }))
    })
}

fn export_request(ctx: &PluginHostContext, request: &Value) -> HostResult {
    let id = string(field(request, "translator"), "translator")?;
    let (translator, format) = TRANSLATORS
        .iter()
        .find(|t| t.id == id)
        .and_then(|t| Some((t, t.export?)))
        .ok_or_else(|| invalid(format!("unknown export translator {id}")))?;
    let options = field(request, "displayOptions");
    if !options.is_null() && options.as_str() != Some("{}") {
        return Err(unavailable("translator display options"));
    }
    let wanted = strings(field(request, "items"), "items")?;
    let collection = opt_string(field(request, "collection"), "collection")?;
    let library = opt_library(field(request, "library"))?.unwrap_or(USER_LIBRARY);
    let include_notes = boolean(field(request, "includeNotes"), "include-notes")?;

    let items = ctx.with_db(false, |db| {
        let keys = if !wanted.is_empty() {
            wanted
        } else if let Some(collection) = collection {
            collection_item_keys(db, collection, false)?
        } else {
            rows(
                db,
                "SELECT key FROM items WHERE library_id = ? AND parent_key IS NULL AND deleted = 0
                 AND item_type <> 'annotation' ORDER BY date_added, key",
                &[SqlValue::Integer(library)],
            )?
            .iter()
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect()
        };
        let mut items = Vec::with_capacity(keys.len());
        for key in &keys {
            let Some((mut data, _)) = item_json(db, key, None, false)? else {
                continue;
            };
            data.remove("notes");
            if include_notes {
                let notes: Vec<Value> = rows(
                    db,
                    "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0
                     ORDER BY date_added, key",
                    &[sql(key)],
                )?
                .iter()
                .filter_map(|r| serde_json::from_str::<Value>(r.get_str("data")?).ok())
                .filter_map(|d| d.get("note").cloned())
                .collect();
                data.insert("notes".to_owned(), Value::Array(notes));
            }
            items.push(Value::Object(data));
        }
        Ok(items)
    })?;

    let text = export_items(&items, format).map_err(|e| invalid(format!("export failed: {e}")))?;
    Ok(json!({
        "filename": format!("export.{}", translator.extension),
        "contentType": translator.content_type,
        "text": text,
        "count": items.len(),
    }))
}

// ============================================================================
// 7. annotations.*
// ============================================================================

/// `Zotero.Annotations.COLORS`, the default first.
const ANNOTATION_COLORS: &[(&str, &str)] = &[
    ("general-yellow", "#ffd400"),
    ("general-red", "#ff6666"),
    ("general-green", "#5fb236"),
    ("general-blue", "#2ea8e5"),
    ("general-purple", "#a28ae5"),
    ("general-magenta", "#e56eee"),
    ("general-orange", "#f19837"),
    ("general-gray", "#aaaaaa"),
];
/// Zotero's limit on the serialised position of one annotation.
const MAX_POSITION_CHARS: usize = 65_000;

fn handle_annotations(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> HostResult {
    match func {
        "annotation-colors" => Ok(Value::Array(
            ANNOTATION_COLORS
                .iter()
                .map(|(id, hex)| json!({ "id": id, "hex": hex }))
                .collect(),
        )),
        "list-annotations" | "get-annotations" | "get-annotation-image" => {
            require_any_cap(meta.grants, &["annotations.read"])?;
            ctx.with_db(false, |db| match func {
                "list-annotations" => {
                    let (attachment, library) = attachment_ref(db, arg(args, 0))?;
                    let read_only = library_read_only(db, library)?;
                    let mut found: Vec<Value> = rows(
                        db,
                        "SELECT key, data, date_modified FROM annotations WHERE attachment_key = ?",
                        &[sql(&attachment)],
                    )?
                    .iter()
                    .map(|row| annotation_record(row, &attachment, library, read_only))
                    .collect::<HostResult<_>>()?;
                    found.sort_by(|a, b| a["sortIndex"].as_str().cmp(&b["sortIndex"].as_str()));
                    Ok(Value::Array(found))
                }
                "get-annotations" => {
                    let mut out = Vec::new();
                    for reference in list(arg(args, 0), "refs")? {
                        let key = string(field(reference, "key"), "key")?;
                        let library = uint(field(reference, "library"), "library")? as i64;
                        out.push(load_annotation(db, key, library)?.unwrap_or(Value::Null));
                    }
                    Ok(Value::Array(out))
                }
                _ => {
                    let reference = arg(args, 0);
                    let key = string(field(reference, "key"), "key")?;
                    let library = uint(field(reference, "library"), "library")? as i64;
                    if load_annotation(db, key, library)?.is_none() {
                        return Err(ComponentImportError::not_found(format!("annotation {key}")));
                    }
                    // Zinc keeps no rendered images of annotations.
                    Ok(Value::Null)
                }
            })
        }
        "create-annotations" | "update-annotations" | "remove-annotations" => {
            require_any_cap(meta.grants, &["annotations.write"])?;
            ctx.with_db(true, |db| match func {
                "create-annotations" => create_annotations(db, args),
                "update-annotations" => update_annotations(db, args),
                _ => remove_annotations(db, args),
            })
        }
        other => Err(unavailable(format_args!("annotations.{other}"))),
    }
}

/// An `item-ref` that must name a file attachment of that library.
fn attachment_ref(db: &dyn SqlBackend, reference: &Value) -> HostResult<(String, i64)> {
    let key = string(field(reference, "key"), "key")?;
    let library = uint(field(reference, "library"), "library")? as i64;
    require_attachment(db, key).map_err(core_err_to_import_err)?;
    if library_of_item(db, key).map_err(core_err_to_import_err)? != Some(library) {
        return Err(ComponentImportError::not_found(format!("attachment {key}")));
    }
    Ok((key.to_owned(), library))
}

fn library_read_only(db: &dyn SqlBackend, library: i64) -> HostResult<bool> {
    Ok(get_library(db, library)
        .map_err(core_err_to_import_err)?
        .is_some_and(|l| !l.editable))
}

/// The stored row of annotation `key` if it is in `library`.
fn annotation_row(db: &dyn SqlBackend, key: &str, library: i64) -> HostResult<Option<SqlRow>> {
    Ok(rows(
        db,
        "SELECT a.key, a.attachment_key, a.data, a.date_modified FROM annotations a
         JOIN items i ON i.key = a.attachment_key WHERE a.key = ? AND i.library_id = ?",
        &[sql(key), SqlValue::Integer(library)],
    )?
    .into_iter()
    .next())
}

fn load_annotation(db: &dyn SqlBackend, key: &str, library: i64) -> HostResult<Option<Value>> {
    let Some(row) = annotation_row(db, key, library)? else {
        return Ok(None);
    };
    let attachment = row.get_str("attachment_key").unwrap_or("");
    annotation_record(&row, attachment, library, library_read_only(db, library)?).map(Some)
}

/// The WIT `annotation` record of a stored row (Zotero reader JSON).
fn annotation_record(
    row: &SqlRow,
    attachment: &str,
    library: i64,
    library_read_only: bool,
) -> HostResult {
    let data: Value =
        serde_json::from_str(row.get_str("data").unwrap_or("{}")).map_err(internal)?;
    let text_of = |name: &str| data.get(name).and_then(Value::as_str);
    let kind = match text_of("type") {
        Some(kind @ ("highlight" | "underline" | "note" | "image" | "ink" | "text")) => kind,
        _ => "note",
    };
    let millis = |iso: Option<&str>| iso.and_then(parse_iso_ms).map(|ms| ms.max(0));
    let modified = millis(text_of("dateModified"))
        .or_else(|| millis(row.get_str("date_modified")))
        .unwrap_or(0);
    let external = field(&data, "isExternal").as_bool() == Some(true);
    let tags: Vec<Value> = field(&data, "tags")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().or_else(|| t.get("name")?.as_str()))
        .map(|name| json!({ "name": name, "color": null }))
        .collect();
    Ok(json!({
        "key": row.get_str("key").unwrap_or(""),
        "library": library,
        "attachment": attachment,
        "kind": kind,
        "color": text_of("color").unwrap_or(ANNOTATION_COLORS[0].1),
        "text": text_of("text"),
        "comment": text_of("comment").unwrap_or(""),
        "pageLabel": text_of("pageLabel"),
        "sortIndex": text_of("sortIndex").unwrap_or(""),
        "position": position_record(field(&data, "position"))?,
        "tags": tags,
        "authorName": text_of("authorName"),
        "isExternal": external,
        "readOnly": library_read_only || external,
        "hasImage": false,
        "dateAdded": millis(text_of("dateAdded")).unwrap_or(modified),
        "dateModified": modified,
    }))
}

/// Stored position JSON (a PDF position, or an EPUB / snapshot selector) as the WIT `position`.
fn position_record(stored: &Value) -> HostResult {
    let parsed: Value;
    let stored = match stored.as_str() {
        Some(text) => {
            parsed = serde_json::from_str(text).map_err(internal)?;
            &parsed
        }
        None => stored,
    };
    let numbers = |v: &Value| -> Vec<f64> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .collect()
    };
    let boxes = |name: &str| -> Vec<Vec<f64>> {
        field(stored, name)
            .as_array()
            .into_iter()
            .flatten()
            .map(numbers)
            .filter(|r| r.len() == 4)
            .collect()
    };
    let paths: Vec<Vec<f64>> = field(stored, "paths")
        .as_array()
        .into_iter()
        .flatten()
        .map(numbers)
        .collect();
    let selector = stored.get("type").is_some().then(|| stored.to_string());
    Ok(json!({
        "pageIndex": field(stored, "pageIndex").as_u64(),
        "rects": boxes("rects"),
        "nextPageRects": boxes("nextPageRects"),
        "paths": paths,
        "width": field(stored, "width").as_f64(),
        "fontSize": field(stored, "fontSize").as_f64(),
        "rotation": field(stored, "rotation").as_f64().map(|r| r as u32),
        "selector": selector,
    }))
}

/// The JSON a WIT `position` is stored as.
fn stored_position(position: &Value) -> HostResult {
    let stored = match opt_string(field(position, "selector"), "selector")? {
        Some(selector) => Value::Object(
            serde_json::from_str(selector)
                .map_err(|_| invalid("selector must be a JSON object"))?,
        ),
        None => {
            let mut out = Map::new();
            out.insert("rects".to_owned(), field(position, "rects").clone());
            for name in ["pageIndex", "width", "fontSize", "rotation"] {
                if !field(position, name).is_null() {
                    out.insert(name.to_owned(), field(position, name).clone());
                }
            }
            for name in ["nextPageRects", "paths"] {
                if field(position, name).as_array().is_some_and(|a| !a.is_empty()) {
                    out.insert(name.to_owned(), field(position, name).clone());
                }
            }
            Value::Object(out)
        }
    };
    if stored.to_string().len() > MAX_POSITION_CHARS {
        return Err(ComponentImportError::limit_exceeded(format!(
            "an annotation position is at most {MAX_POSITION_CHARS} characters"
        )));
    }
    Ok(stored)
}

fn annotation_kind(value: &Value) -> HostResult<&str> {
    match string(value, "kind")? {
        kind @ ("highlight" | "underline" | "note" | "image" | "ink" | "text") => Ok(kind),
        other => Err(invalid(format!("unknown annotation kind {other}"))),
    }
}

fn tag_list(value: &Value) -> HostResult {
    Ok(Value::Array(
        strings(value, "tags")?
            .into_iter()
            .map(|name| json!({ "name": name }))
            .collect(),
    ))
}

fn create_annotations(db: &dyn SqlBackend, args: &[Value]) -> HostResult {
    let (attachment, library) = attachment_ref(db, arg(args, 0))?;
    let now = now_iso();
    let mut stored = Vec::new();
    let mut keys = HashSet::new();
    for item in list(arg(args, 1), "items")? {
        let exists = |key: &str| -> HostResult<bool> {
            Ok(!rows(db, "SELECT 1 FROM annotations WHERE key = ?", &[sql(key)])?.is_empty())
        };
        let key = match opt_string(field(item, "key"), "key")? {
            Some(key) => {
                if !is_valid_key(key) {
                    return Err(invalid("key must be 8 letters or digits"));
                }
                if exists(key)? || !keys.insert(key.to_owned()) {
                    return Err(ComponentImportError::wit("conflict", format!("key {key} is taken")));
                }
                key.to_owned()
            }
            None => loop {
                let key = generate_key();
                if !exists(&key)? && keys.insert(key.clone()) {
                    break key;
                }
            },
        };
        let position = stored_position(field(item, "position"))?;
        let page = field(&position, "pageIndex").as_u64().unwrap_or(0);
        let optional = |name: &str| opt_string(field(item, name), name);
        let mut data = json!({
            "id": key,
            "type": annotation_kind(field(item, "kind"))?,
            "color": optional("color")?.unwrap_or(ANNOTATION_COLORS[0].1),
            "comment": optional("comment")?.unwrap_or(""),
            "pageLabel": optional("pageLabel")?.map_or_else(|| (page + 1).to_string(), str::to_owned),
            "sortIndex": optional("sortIndex")?.map_or_else(|| format!("{page:05}|000000|00000"), str::to_owned),
            "position": position,
            "tags": tag_list(field(item, "tags"))?,
            "dateAdded": now,
            "dateModified": now,
        });
        for name in ["text", "authorName"] {
            if let Some(value) = optional(name)? {
                data[name] = json!(value);
            }
        }
        if field(item, "isExternal").as_bool() == Some(true) {
            data["isExternal"] = json!(true);
        }
        stored.push(data);
    }
    upsert_annotations(db, &attachment, &stored).map_err(core_err_to_import_err)?;
    reindex(db, &attachment);
    let mut out = Vec::with_capacity(stored.len());
    for data in &stored {
        let key = data["id"].as_str().unwrap_or("");
        out.extend(load_annotation(db, key, library)?);
    }
    Ok(Value::Array(out))
}

fn update_annotations(db: &dyn SqlBackend, args: &[Value]) -> HostResult {
    let library = uint(arg(args, 0), "library")? as i64;
    let mut changes: Vec<(String, Map<String, Value>)> = Vec::new();
    for patch in list(arg(args, 1), "patches")? {
        let mut set = Map::new();
        for name in ["color", "text", "comment", "pageLabel", "sortIndex"] {
            if let Some(value) = opt_string(field(patch, name), name)? {
                set.insert(name.to_owned(), json!(value));
            }
        }
        if !field(patch, "kind").is_null() {
            let kind = annotation_kind(field(patch, "kind"))?;
            if !matches!(kind, "highlight" | "underline") {
                return Err(invalid("only highlight and underline can be switched"));
            }
            set.insert("type".to_owned(), json!(kind));
        }
        if !field(patch, "position").is_null() {
            set.insert("position".to_owned(), stored_position(field(patch, "position"))?);
        }
        if !field(patch, "tags").is_null() {
            set.insert("tags".to_owned(), tag_list(field(patch, "tags"))?);
        }
        changes.push((string(field(patch, "key"), "key")?.to_owned(), set));
    }

    let now = now_iso();
    let mut attachments = BTreeSet::new();
    in_tx(db, || {
        for (key, set) in &changes {
            let found = db.query_rows(
                "SELECT a.attachment_key, a.data FROM annotations a JOIN items i ON i.key = a.attachment_key
                 WHERE a.key = ? AND i.library_id = ?",
                &[sql(key), SqlValue::Integer(library)],
            )?;
            let Some(row) = found.first() else {
                return Err(zn_base::error::CoreError::http(404, format!("annotation {key}")));
            };
            let attachment = row.get_str("attachment_key").unwrap_or("").to_owned();
            assert_item_writable(db, &attachment)?;
            let mut data: Map<String, Value> =
                serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
            if set.contains_key("type")
                && !matches!(
                    data.get("type").and_then(Value::as_str),
                    Some("highlight" | "underline")
                )
            {
                return Err(zn_base::error::CoreError::http(
                    400,
                    "only highlight and underline can be switched",
                ));
            }
            data.extend(set.clone());
            data.insert("dateModified".to_owned(), json!(now));
            db.execute(
                "UPDATE annotations SET data = ?, date_modified = ? WHERE key = ?",
                &[SqlValue::Text(serde_json::to_string(&data)?), sql(&now), sql(key)],
            )?;
            attachments.insert(attachment);
        }
        Ok(())
    })
    .map_err(core_err_to_import_err)?;
    for attachment in &attachments {
        reindex(db, attachment);
    }
    let mut out = Vec::with_capacity(changes.len());
    for (key, _) in &changes {
        out.extend(load_annotation(db, key, library)?);
    }
    Ok(Value::Array(out))
}

fn remove_annotations(db: &dyn SqlBackend, args: &[Value]) -> HostResult {
    let library = uint(arg(args, 0), "library")? as i64;
    let keys = keys_arg(arg(args, 1))?;
    let mut attachments = BTreeSet::new();
    in_tx(db, || {
        for key in &keys {
            let found = db.query_rows(
                "SELECT a.attachment_key FROM annotations a JOIN items i ON i.key = a.attachment_key
                 WHERE a.key = ? AND i.library_id = ?",
                &[sql(key), SqlValue::Integer(library)],
            )?;
            let Some(attachment) = found.first().and_then(|r| r.get_str("attachment_key")) else {
                continue;
            };
            assert_item_writable(db, attachment)?;
            db.execute("DELETE FROM annotations WHERE key = ?", &[sql(key)])?;
            attachments.insert(attachment.to_owned());
        }
        Ok(())
    })
    .map_err(core_err_to_import_err)?;
    for attachment in &attachments {
        reindex(db, attachment);
    }
    Ok(Value::Null)
}

// ============================================================================
// 8. net.send
// ============================================================================

fn net_error(tag: &str, message: impl Into<String>) -> ComponentImportError {
    ComponentImportError::wit(tag, message)
}

fn net_unit_error(tag: &str) -> ComponentImportError {
    ComponentImportError::Wit(json!({ "tag": tag }))
}

fn transport_error(error: ureq::Error) -> ComponentImportError {
    let message = error.to_string();
    match error {
        ureq::Error::Timeout(_) => net_unit_error("timeout"),
        ureq::Error::BodyExceedsLimit(_) => net_unit_error("too-large"),
        ureq::Error::HostNotFound => net_error("dns", message),
        ureq::Error::Tls(_) => net_error("tls", message),
        ureq::Error::Io(_) if message.contains("certificate") => net_error("tls", message),
        ureq::Error::Io(_) | ureq::Error::ConnectionFailed => net_error("connection", message),
        _ => net_error("other", message),
    }
}

/// `net-error` is its own type, so an unwired request call answers with its `other` case.
fn handle_net(meta: &HostCallMeta<'_>, func: &str, args: &[Value]) -> HostResult {
    let offline = std::env::var("ZN_OFFLINE").as_deref() == Ok("1");
    let unwired = || format!("net.{func} is not available in this version of Zinc");
    match func {
        "send" => {
            let hosts = meta.grants.map(|g| g.net_hosts.as_slice()).unwrap_or_default();
            send_plugin_request(hosts, arg(args, 0), &SystemResolver::default(), offline)
        }
        "send-streamed" | "download" => Err(net_error("other", unwired())),
        "send-many" => Ok(Value::Array(
            list(arg(args, 0), "reqs")?
                .iter()
                .map(|_| json!({ "tag": "err", "val": { "tag": "other", "val": unwired() } }))
                .collect(),
        )),
        // There are no cookie jars and no cancellable requests: nothing to list, stop or clear.
        "list-cookies" => Ok(json!([])),
        "cancel" | "clear-cookie-jar" => Ok(Value::Null),
        "is-online" => Ok(Value::Bool(!offline)),
        other => Err(unavailable(format_args!("net.{other}"))),
    }
}

/// Checks one hop of a plugin request and returns the addresses it may connect to, and whether
/// the grant that matched is for a private destination.
///
/// The URL must match a granted `net.hosts` entry, its port must not be Zinc's or Zotero's, and
/// every address its name resolves to must be public unless that exact private host was granted.
fn check_hop(
    hosts: &[String],
    url: &ParsedUrl,
    resolver: &dyn NetResolver,
) -> HostResult<(Vec<SocketAddr>, bool)> {
    let port = match url.scheme.as_str() {
        "http" => url.port.unwrap_or(80),
        "https" => url.port.unwrap_or(443),
        _ => return Err(net_error("blocked", "only http and https are allowed")),
    };
    if FORBIDDEN_PLUGIN_PORTS.contains(&port) {
        return Err(net_error("blocked", "net.hosts"));
    }
    let matched = match_net_host(hosts, &url.href())
        .ok_or_else(|| net_error("blocked", "net.hosts"))?;
    let host = normalize_host(&url.hostname);
    let addresses = if matched.private_host {
        resolve_addresses(&host, resolver)
    } else {
        resolve_public(&host, resolver)
    }
    .map_err(|e| match e.code {
        NetErrorCode::Dns => net_error("dns", e.message),
        NetErrorCode::Blocked => net_error("blocked", e.message),
    })?;
    let addresses: Vec<SocketAddr> = addresses
        .iter()
        .filter_map(|a| a.split('%').next()?.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, port))
        .collect();
    if addresses.is_empty() {
        return Err(net_error("dns", format!("{host} has no address")));
    }
    Ok((addresses, matched.private_host))
}

/// `net.send`: redirects are followed here, one checked and pinned request per hop.
fn send_plugin_request(
    hosts: &[String],
    request: &Value,
    resolver: &dyn NetResolver,
    offline: bool,
) -> HostResult {
    let other = |message: &str| net_error("other", message);
    let url = field(request, "url")
        .as_str()
        .ok_or_else(|| other("the request has no url"))?;
    let mut url = ParsedUrl::parse(url.trim()).map_err(|e| net_error("blocked", e))?;
    let mut method = field(request, "method")
        .as_str()
        .unwrap_or("GET")
        .to_ascii_uppercase();
    if !["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"].contains(&method.as_str()) {
        return Err(other("unknown method"));
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    for header in field(request, "headers").as_array().into_iter().flatten() {
        let (Some(name), Some(value)) = (
            field(header, "name").as_str(),
            field(header, "value").as_str(),
        ) else {
            return Err(other("a header needs a name and a value"));
        };
        // The host owns these.
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "content-length" | "connection" | "cookie" | "transfer-encoding"
        ) || lower.starts_with("proxy-")
            || lower.starts_with("sec-")
        {
            continue;
        }
        headers.push((name.to_owned(), value.to_owned()));
    }
    let credentials = field(request, "credentials");
    if !credentials.is_null() {
        let pair = format!(
            "{}:{}",
            field(credentials, "username").as_str().unwrap_or(""),
            field(credentials, "password").as_str().unwrap_or("")
        );
        headers.push((
            "Authorization".to_owned(),
            format!("Basic {}", base64_encode(pair.as_bytes())),
        ));
    }
    if field(field(request, "cookies"), "tag").as_str() == Some("jar") {
        return Err(other("cookie jars are not available in this version of Zinc"));
    }
    if field(field(request, "retry"), "delaysMs")
        .as_array()
        .is_some_and(|d| !d.is_empty())
    {
        return Err(other("automatic retries are not available in this version of Zinc"));
    }
    let mut body = match field(request, "body") {
        Value::Null => None,
        body => Some(bytes_arg(body)?),
    };
    let timeout = Duration::from_millis(match unsigned(field(request, "timeoutMs")) {
        None => 30_000,
        Some(0) => 600_000,
        Some(ms) => ms.min(600_000),
    });
    let success: Option<Vec<u64>> = field(request, "successCodes")
        .as_array()
        .map(|codes| codes.iter().filter_map(unsigned).collect());
    let follow = field(request, "redirect").as_str() != Some("manual");
    // A larger body would not fit through the component boundary.
    let max_body = unsigned(field(request, "maxResponseBytes"))
        .unwrap_or(u64::MAX)
        .min(MAX_COMPONENT_BYTES_LIST as u64);

    let mut hops = 0;
    loop {
        let (addresses, private) = check_hop(hosts, &url, resolver)?;
        if offline {
            return Err(net_unit_error("offline"));
        }
        url.fragment = None;
        let Hop {
            status,
            headers: received,
            body: received_body,
        } = send_pinned(
            &method,
            &url.href(),
            &headers,
            body.as_deref(),
            timeout,
            addresses,
            private,
            max_body,
        )
        .map_err(transport_error)?;

        let location = received
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.as_str());
        if follow && matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(location) = location {
                if hops == MAX_REDIRECTS {
                    return Err(other("too many redirects"));
                }
                hops += 1;
                let next = url
                    .resolve(location)
                    .map_err(|e| net_error("blocked", e))?;
                if next.origin() != url.origin() {
                    // Keys and tokens do not follow to another origin.
                    headers.retain(|(name, _)| {
                        ["accept", "accept-language", "user-agent", "content-type"]
                            .iter()
                            .any(|safe| name.eq_ignore_ascii_case(safe))
                    });
                }
                if (status == 303 && method != "HEAD")
                    || (matches!(status, 301 | 302) && method == "POST")
                {
                    method = "GET".to_owned();
                    body = None;
                }
                url = next;
                continue;
            }
        }

        let status_text = ureq::http::StatusCode::from_u16(status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or("");
        let response_headers: Vec<Value> = received
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        let response = json!({
            "status": status,
            "statusText": status_text,
            "url": url.href(),
            "headers": response_headers,
            "body": bytes_value(&received_body),
        });
        let succeeded = match &success {
            None => (200..300).contains(&status),
            Some(codes) => codes.is_empty() || codes.contains(&u64::from(status)),
        };
        return if succeeded {
            Ok(response)
        } else {
            Err(ComponentImportError::Wit(
                json!({ "tag": "unexpected-status", "val": response }),
            ))
        };
    }
}

// ============================================================================
// 9. clipboard.*
// ============================================================================

/// The system clipboard belongs to the app's window, which this host cannot reach: say so
/// instead of keeping text nobody can paste.
fn handle_clipboard(meta: &HostCallMeta<'_>, func: &str) -> HostResult {
    let capability = match func {
        "write" => "clipboard.write",
        "read" => "clipboard.read",
        other => return Err(unavailable(format_args!("clipboard.{other}"))),
    };
    require_any_cap(meta.grants, &[capability])?;
    Err(unavailable("the clipboard"))
}

// ============================================================================
// 10. shell.open-url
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
        let rest = trimmed.split_once("://").map_or("", |(_, rest)| rest);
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
) -> HostResult {
    if func != "open-url" {
        return Err(unavailable(format_args!("shell.{func}")));
    }
    require_any_cap(meta.grants, &["shell.open-url", "shell.open"])?;
    let url = validate_external_shell_url(string(arg(args, 0), "url")?).map_err(invalid)?;
    let failed = |e: String| internal(format_args!("shell open failed: {e}"));
    if let Some(handler) = &ctx.shell_open_handler {
        handler(&url).map_err(failed)?;
    } else {
        zn_base::util::os_open::open_external_url(&url).map_err(|e| failed(e.to_string()))?;
    }
    Ok(Value::Null)
}

// ============================================================================
// 11. secrets.* (free: a plugin only ever sees its own)
// ============================================================================

fn handle_secrets(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> HostResult {
    let dir = ctx.secrets_dir.as_deref().or(meta.fallback_secrets_dir);
    let mut map = ctx.load_secrets_map(meta.plugin_id, dir);
    match func {
        "list-names" => Ok(json!(map.keys().collect::<Vec<_>>())),
        "get" | "set" | "delete" => {
            let name = string(arg(args, 0), "name")?;
            plugin_secrets::check_name(name).map_err(secret_error)?;
            match func {
                "get" => return Ok(json!(map.get(name))),
                "set" => {
                    let value = string(arg(args, 1), "value")?;
                    plugin_secrets::check_write(&map, name, value).map_err(secret_error)?;
                    map.insert(name.to_owned(), value.to_owned());
                }
                _ => {
                    if map.remove(name).is_none() {
                        return Ok(Value::Null);
                    }
                }
            }
            ctx.save_secrets_map(meta.plugin_id, dir, &map)?;
            Ok(Value::Null)
        }
        other => Err(unavailable(format_args!("secrets.{other}"))),
    }
}

// ============================================================================
// 12. l10n.* (free, Fluent-style `{$var}` placeholder substitution)
// ============================================================================

/// Apart from unknown names, nothing here fails: the `l10n` functions have no result type, so an
/// error would trap the plugin.
fn handle_l10n(
    ctx: &PluginHostContext,
    meta: &HostCallMeta<'_>,
    func: &str,
    args: &[Value],
) -> HostResult {
    let locale = ctx.current_locale();
    Ok(match func {
        "locale" => Value::String(locale),
        "format" => {
            let table = load_plugin_l10n_table(meta.plugin_dir, &locale);
            Value::String(format_message(&table, arg(args, 0)))
        }
        "format-many" => {
            let table = load_plugin_l10n_table(meta.plugin_dir, &locale);
            Value::Array(
                arg(args, 0)
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|m| Value::String(format_message(&table, m)))
                    .collect(),
            )
        }
        "has-message" => {
            let id = arg(args, 0).as_str().unwrap_or("");
            Value::Bool(plugin_locales(meta.plugin_dir).iter().any(|tag| {
                load_plugin_l10n_table(meta.plugin_dir, tag).contains_key(id)
            }))
        }
        "plugin-locales" => json!(plugin_locales(meta.plugin_dir)),
        "format-date" => {
            let with_time = arg(args, 2).as_bool() == Some(true);
            Value::String(date_text(unsigned(arg(args, 0)).unwrap_or(0), with_time))
        }
        "format-number" => {
            let value = arg(args, 0).as_f64().unwrap_or(0.0);
            Value::String(match unsigned(arg(args, 1)) {
                Some(digits) => {
                    let precision = digits.min(20) as usize;
                    format!("{value:.precision$}")
                }
                None => value.to_string(),
            })
        }
        other => return Err(unavailable(format_args!("l10n.{other}"))),
    })
}

/// `YYYY-MM-DD`, with ` HH:MM` when asked, in UTC.
fn date_text(epoch_ms: u64, with_time: bool) -> String {
    let iso = format_iso_utc(i64::try_from(epoch_ms / 1000).unwrap_or(0));
    let end = if with_time { 16 } else { 10 };
    iso.get(..end).unwrap_or(&iso).replace('T', " ")
}

/// Formats one `l10n-ref`: the message, else its fallback, else its id.
fn format_message(table: &BTreeMap<String, String>, message: &Value) -> String {
    let id = field(message, "id").as_str().unwrap_or("");
    let pattern = table
        .get(id)
        .map(String::as_str)
        .or_else(|| field(message, "fallback").as_str())
        .unwrap_or(id);
    let vars: Map<String, Value> = field(message, "args")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let name = field(a, "name").as_str()?;
            let value = field(field(a, "value"), "val");
            let value = match field(field(a, "value"), "tag").as_str()? {
                "date" => Value::String(date_text(unsigned(value)?, false)),
                // s64 arrives as `{"$big": "..."}`.
                "integer" => value.get("$big").cloned().unwrap_or_else(|| value.clone()),
                _ => value.clone(),
            };
            Some((name.to_owned(), value))
        })
        .collect();
    substitute_fluent_vars(pattern, Some(&vars))
}

fn plugin_locales(plugin_dir: Option<&Path>) -> Vec<String> {
    let Some(entries) = plugin_dir.and_then(|dir| fs::read_dir(dir.join("locale")).ok()) else {
        return Vec::new();
    };
    let mut tags: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    tags.sort();
    tags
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

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// Checks arguments and replies against the published WIT, so a test cannot pass with a shape
    /// a plugin's bindings would refuse.
    mod wit {
        use std::sync::LazyLock;

        use serde_json::Value;
        use wit_parser::{Function, Resolve, Type, TypeDefKind};

        use crate::sandbox::camel_case;

        static RESOLVE: LazyLock<Resolve> = LazyLock::new(|| {
            let mut resolve = Resolve::default();
            resolve
                .push_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../plugin-api/wit"))
                .expect("the plugin WIT parses");
            resolve
        });

        fn function(iface: &str, func: &str) -> &'static Function {
            RESOLVE
                .interfaces
                .iter()
                .find(|(_, i)| i.name.as_deref() == Some(iface))
                .and_then(|(_, i)| i.functions.get(func))
                .unwrap_or_else(|| panic!("{iface}.{func} is not in the WIT"))
        }

        fn check(ty: &Type, value: &Value, at: &str) {
            let Type::Id(id) = ty else {
                let ok = match ty {
                    Type::Bool => value.is_boolean(),
                    Type::U8 | Type::U16 | Type::U32 => value.is_u64(),
                    Type::S8 | Type::S16 | Type::S32 => value.is_i64(),
                    // A plugin's 64-bit arguments arrive as `{"$big": "..."}`.
                    Type::U64 => value.is_u64() || value["$big"].is_string(),
                    Type::S64 => value.is_i64() || value["$big"].is_string(),
                    Type::F32 | Type::F64 => value.is_number(),
                    Type::Char | Type::String => value.is_string(),
                    _ => false,
                };
                assert!(ok, "{at}: {value} is not a {ty:?}");
                return;
            };
            match &RESOLVE.types[*id].kind {
                TypeDefKind::Type(inner) => check(inner, value, at),
                TypeDefKind::Option(inner) => {
                    if !value.is_null() {
                        check(inner, value, at);
                    }
                }
                TypeDefKind::Record(record) => {
                    let map = value
                        .as_object()
                        .unwrap_or_else(|| panic!("{at}: {value} is not a record"));
                    for f in &record.fields {
                        let member = map.get(&camel_case(&f.name)).unwrap_or(&Value::Null);
                        check(&f.ty, member, &format!("{at}.{}", f.name));
                    }
                    for key in map.keys() {
                        assert!(
                            record.fields.iter().any(|f| camel_case(&f.name) == *key),
                            "{at}: unknown field {key}"
                        );
                    }
                }
                TypeDefKind::Variant(variant) => {
                    let case = variant
                        .cases
                        .iter()
                        .find(|c| value["tag"].as_str() == Some(c.name.as_str()))
                        .unwrap_or_else(|| panic!("{at}: {value} names no case"));
                    if let Some(inner) = &case.ty {
                        check(inner, &value["val"], &format!("{at}.{}", case.name));
                    }
                }
                TypeDefKind::Enum(cases) => assert!(
                    cases.cases.iter().any(|c| value.as_str() == Some(c.name.as_str())),
                    "{at}: {value} is not a case"
                ),
                TypeDefKind::Flags(flags) => {
                    let map = value
                        .as_object()
                        .unwrap_or_else(|| panic!("{at}: {value} is not flags"));
                    for key in map.keys() {
                        assert!(
                            flags.flags.iter().any(|f| camel_case(&f.name) == *key),
                            "{at}: unknown flag {key}"
                        );
                    }
                }
                TypeDefKind::List(inner) => {
                    if matches!(inner, Type::U8) && value.get("$bytes").is_some() {
                        return;
                    }
                    let items = value
                        .as_array()
                        .unwrap_or_else(|| panic!("{at}: {value} is not a list"));
                    for (i, item) in items.iter().enumerate() {
                        check(inner, item, &format!("{at}[{i}]"));
                    }
                }
                TypeDefKind::Tuple(tuple) => {
                    let items = value
                        .as_array()
                        .unwrap_or_else(|| panic!("{at}: {value} is not a tuple"));
                    assert_eq!(items.len(), tuple.types.len(), "{at}: tuple length");
                    for (inner, item) in tuple.types.iter().zip(items) {
                        check(inner, item, at);
                    }
                }
                other => panic!("{at}: unexpected type {}", other.as_str()),
            }
        }

        pub fn check_args(iface: &str, func: &str, args: &[Value]) {
            let params = &function(iface, func).params;
            assert_eq!(args.len(), params.len(), "{iface}.{func}: argument count");
            for (param, value) in params.iter().zip(args) {
                check(&param.ty, value, &format!("{iface}.{func}({})", param.name));
            }
        }

        pub fn check_reply(iface: &str, func: &str, reply: Result<&Value, &Value>) {
            let Some(ty) = &function(iface, func).result else {
                assert!(reply.is_ok(), "{iface}.{func} has no result: {reply:?} would trap");
                return;
            };
            let at = format!("{iface}.{func}");
            let result = match ty {
                Type::Id(id) => match &RESOLVE.types[*id].kind {
                    TypeDefKind::Result(result) => Some(result),
                    _ => None,
                },
                _ => None,
            };
            match (result, reply) {
                (Some(result), Ok(value)) => {
                    if let Some(ok) = &result.ok {
                        check(ok, value, &at);
                    }
                }
                (Some(result), Err(error)) => {
                    if let Some(err) = &result.err {
                        check(err, error, &at);
                    }
                }
                (None, Ok(value)) => check(ty, value, &at),
                (None, Err(error)) => panic!("{at} cannot report {error}: the call would trap"),
            }
        }
    }

    /// The id of the BibTeX translator.
    const BIBTEX: &str = "9cb70025-a888-4a29-a210-93ec52da40d4";

    struct Host {
        ctx: PluginHostContext,
        grants: Grants,
        dir: PathBuf,
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    impl Host {
        fn new(name: &str) -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "zn-host-bridge-{name}-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self {
                ctx: PluginHostContext::new(
                    Some(dir.join("library.sqlite")),
                    Arc::new(CiteRuntime::new()),
                    Some(dir.clone()),
                    Some(dir.join("secrets")),
                ),
                grants: Grants::default(),
                dir,
            }
        }

        fn grant(&mut self, capabilities: &[&str]) {
            self.grants.capabilities = capabilities.iter().map(|c| (*c).to_owned()).collect();
        }

        /// One import as a plugin makes it; arguments and reply are checked against the WIT.
        fn call(&self, iface: &str, func: &str, args: Value) -> Result<Value, Value> {
            let args = args.as_array().unwrap().clone();
            wit::check_args(iface, func, &args);
            let meta = HostCallMeta {
                plugin_id: "tests@zinc.test",
                grants: Some(&self.grants),
                manifest: None,
                plugin_dir: Some(&self.dir),
                fallback_secrets_dir: None,
            };
            let reply = match dispatch_host_import(&self.ctx, &meta, iface, func, &args) {
                Ok(Some(value)) => Ok(value),
                Err(ComponentImportError::Wit(error)) => Err(error),
                other => panic!("{iface}.{func}: {other:?}"),
            };
            wit::check_reply(iface, func, reply.as_ref());
            reply
        }

        fn apply(&self, changes: Value) -> Result<Value, Value> {
            self.call("library", "apply", json!([changes, { "skipNotify": false }]))
        }

        /// Puts a file on disk and points the attachment item `key` at it.
        fn attach_file(&self, key: &str) -> PathBuf {
            let file = self.dir.join("paper.pdf");
            fs::write(&file, b"%PDF-1.4").unwrap();
            self.ctx
                .with_db(true, |db| {
                    db.execute(
                        "UPDATE attachments SET path = ? WHERE item_key = ?",
                        &[sql(&file.to_string_lossy()), sql(key)],
                    )
                    .map_err(core_err_to_import_err)
                })
                .unwrap();
            file
        }

        fn summary(&self, key: &str) -> Value {
            self.call(
                "library",
                "get-summaries",
                json!([[key], [], { "tags": true }, true]),
            )
            .unwrap()[0]
                .clone()
        }
    }

    fn item(key: &str, data: Value) -> Value {
        json!({ "tag": "create-item", "val": { "key": key, "data": data.to_string() } })
    }

    fn paper(key: &str, title: &str) -> Value {
        item(key, json!({ "itemType": "journalArticle", "title": title }))
    }

    fn pdf_of(key: &str, parent: &str) -> Value {
        item(
            key,
            json!({ "itemType": "attachment", "parentItem": parent, "linkMode": "imported_file",
                    "contentType": "application/pdf", "title": "paper.pdf" }),
        )
    }

    fn count_query(tag: &str) -> Value {
        json!([{ "scope": { "tag": "all" }, "tags": [tag], "textMode": "everything", "expand": {},
                 "fields": [], "sort": [], "limit": 0, "offset": 0 }])
    }

    /// The calls the four sample plugins make, each with only the permissions its manifest asks
    /// for, against the real handlers.
    #[test]
    fn the_sample_plugins_calls_work_against_the_real_handlers() {
        let mut host = Host::new("samples");
        host.grant(&["library.write", "library.fulltext.write", "annotations.write"]);
        host.apply(json!([
            paper("AAAA1111", "Perfusion"),
            paper("BBBB2222", "No text"),
            pdf_of("ATT00001", "AAAA1111"),
        ]))
        .unwrap();
        host.call("fulltext", "set-content", json!(["ATT00001", "The quick brown fox"]))
            .unwrap();
        let annotation = json!({
            "kind": "highlight", "text": "First", "position": { "pageIndex": 0,
            "rects": [[10.0, 20.0, 100.0, 35.0]], "nextPageRects": [], "paths": [] },
            "tags": ["key"], "isExternal": false,
        });
        host.call(
            "annotations",
            "create-annotations",
            json!([{ "library": 1, "key": "ATT00001" }, [annotation]]),
        )
        .unwrap();

        // word-count
        host.grant(&["library.read", "library.fulltext.read"]);
        let found = host
            .call(
                "library",
                "get-summaries",
                json!([["AAAA1111", "BBBB2222", "ZZZZZZZZ"], [], {}, false]),
            )
            .unwrap();
        assert_eq!(found[0]["bestAttachment"], "ATT00001");
        assert_eq!(found[1]["bestAttachment"], Value::Null);
        assert_eq!(found[2], Value::Null);
        let content = host
            .call("fulltext", "get-content", json!(["ATT00001"]))
            .unwrap();
        assert_eq!(content["text"], "The quick brown fox");

        // quick-tags and mcp-tools
        host.grant(&["library.read", "library.write"]);
        let applied = host
            .apply(json!([{ "tag": "add-tags", "val": {
                "items": ["AAAA1111", "BBBB2222"], "tags": [{ "name": "alpha", "kind": "manual" }] } }]))
            .unwrap();
        assert_eq!(applied["changed"], 2);
        assert_eq!(host.summary("BBBB2222")["tags"][0]["name"], "alpha");
        let count = host.call("library", "count-items", count_query("alpha")).unwrap();
        assert_eq!(count, 2);

        // highlight-export
        host.grant(&["annotations.read", "library.write"]);
        let listed = host
            .call("annotations", "list-annotations", json!([{ "library": 1, "key": "ATT00001" }]))
            .unwrap();
        assert_eq!(listed[0]["text"], "First");
        assert_eq!(listed[0]["kind"], "highlight");
        let note = json!({ "itemType": "note", "parentItem": "AAAA1111", "note": "<p>First</p>" });
        let created = host
            .apply(json!([{ "tag": "create-item", "val": { "library": 1, "data": note.to_string() } }]))
            .unwrap();
        assert_eq!(created["created"].as_array().unwrap().len(), 1);

        // A refused change stops the whole batch and names itself.
        let error = host
            .apply(json!([
                paper("CCCC3333", "Rolled back"),
                { "tag": "trash-items", "val": ["AAAA1111"] },
            ]))
            .unwrap_err();
        assert_eq!(error["index"], 1);
        assert_eq!(error["error"]["val"], "library.trash");
        host.grant(&["library.read"]);
        assert_eq!(host.summary("CCCC3333"), Value::Null);
    }

    #[test]
    fn erasing_needs_its_own_permission_and_a_trashed_item() {
        let mut host = Host::new("erase");
        host.grant(&["library.read", "library.write"]);
        host.apply(json!([paper("AAAA1111", "Keep me")])).unwrap();
        let erase = json!([{ "tag": "erase-items", "val": ["AAAA1111"] }]);

        let denied = host.apply(erase.clone()).unwrap_err();
        assert_eq!(denied["error"], json!({ "tag": "permission-denied", "val": "library.erase" }));
        let denied = host
            .apply(json!([{ "tag": "update-item", "val": { "key": "AAAA1111", "patch": "{\"deleted\":1}" } }]))
            .unwrap_err();
        assert_eq!(denied["error"]["val"], "library.trash");

        host.grant(&["library.read", "library.write", "library.trash", "library.erase"]);
        let refused = host.apply(erase.clone()).unwrap_err();
        assert_eq!(refused["error"]["tag"], "conflict");
        assert_eq!(host.summary("AAAA1111")["inTrash"], false);

        host.apply(json!([{ "tag": "trash-items", "val": ["AAAA1111"] }]))
            .unwrap();
        host.apply(erase).unwrap();
        assert_eq!(host.summary("AAAA1111"), Value::Null);
    }

    #[test]
    fn exports_and_file_paths_need_their_own_permissions() {
        let mut host = Host::new("paths");
        host.grant(&["library.write"]);
        host.apply(json!([paper("AAAA1111", "Exported title"), pdf_of("ATT00001", "AAAA1111")]))
            .unwrap();
        let file = host.attach_file("ATT00001");
        let export = json!([{ "translator": BIBTEX, "items": ["AAAA1111"], "includeNotes": false }]);

        host.grant(&["library.translate"]);
        let denied = host.call("translate", "export-items", export.clone()).unwrap_err();
        assert_eq!(denied["val"], "library.read");

        host.grant(&["library.translate", "library.read"]);
        let exported = host.call("translate", "export-items", export).unwrap();
        assert!(exported["text"].as_str().unwrap().contains("Exported title"));
        let info = host.call("attachments", "get-info", json!([["ATT00001"]])).unwrap();
        assert_eq!(info[0]["path"], Value::Null);
        assert_eq!(info[0]["fileExists"], true);
        let denied = host
            .call("attachments", "read-file-all", json!(["ATT00001", 100]))
            .unwrap_err();
        assert_eq!(denied["val"], "library.files.read");

        host.grant(&["library.read", "library.files.paths"]);
        let info = host.call("attachments", "get-info", json!([["ATT00001"]])).unwrap();
        assert_eq!(info[0]["path"], json!(file.to_string_lossy()));
    }

    #[test]
    fn imported_text_cannot_pull_in_files_from_disk() {
        let mut host = Host::new("import");
        let secret = host.dir.join("secret.pdf");
        fs::write(&secret, b"%PDF-1.4 private").unwrap();
        host.grant(&["library.translate", "library.write", "library.read"]);
        let text = format!(
            "@article{{a, title = {{Imported}}, file = {{{}}}}}",
            secret.to_string_lossy().replace('\\', "/")
        );
        let imported = host
            .call("translate", "import-text", json!([{ "text": text }]))
            .unwrap();
        assert_eq!(imported["created"], 1);
        let key = imported["itemKeys"][0].as_str().unwrap();
        assert_eq!(host.summary(key)["attachmentCount"], 0);
    }

    #[test]
    fn secrets_need_no_permission_and_are_sealed_on_disk() {
        let host = Host::new("secrets");
        host.call("secrets", "set", json!(["api.token", "sk-very-secret"]))
            .unwrap();
        assert_eq!(
            host.call("secrets", "get", json!(["api.token"])).unwrap(),
            "sk-very-secret"
        );
        assert_eq!(
            host.call("secrets", "list-names", json!([])).unwrap(),
            json!(["api.token"])
        );
        assert_eq!(
            host.ctx
                .redact_secrets("tests@zinc.test", None, "Bearer sk-very-secret"),
            "Bearer [REDACTED]"
        );
        let dir = host.ctx.secrets_dir.clone().unwrap();
        let raw = fs::read_to_string(plugin_secrets::file_for(&dir, "tests@zinc.test")).unwrap();
        assert!(!raw.contains("sk-very-secret"), "{raw}");
        host.call("secrets", "delete", json!(["api.token"])).unwrap();
        assert_eq!(
            host.call("secrets", "get", json!(["api.token"])).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn calls_that_are_not_wired_say_so() {
        let mut host = Host::new("unwired");
        host.grant(&["clipboard.write", "library.read", "library.write"]);
        let reply = host
            .call("clipboard", "write", json!([{ "text": "copied" }]))
            .unwrap_err();
        assert_eq!(reply["tag"], "unavailable");
        let reply = host
            .call("library", "find-duplicates", json!([null]))
            .unwrap_err();
        assert_eq!(reply["tag"], "unavailable");
        // `net` calls fail with `net-error` values, which have no `unavailable` case.
        let request = get("https://example.org/");
        let reply = host
            .call("net", "send-streamed", json!([request]))
            .unwrap_err();
        assert_eq!(reply["tag"], "other");
        let reply = host.call("net", "send-many", json!([[request]])).unwrap();
        assert_eq!(reply[0]["val"]["tag"], "other");
        let meta = HostCallMeta {
            plugin_id: "tests@zinc.test",
            grants: Some(&host.grants),
            manifest: None,
            plugin_dir: None,
            fallback_secrets_dir: None,
        };
        // Names that are not in the WIT are not served.
        for (iface, func) in [("library", "create-item"), ("library", "delete-item"), ("shell", "open-external")] {
            let reply = dispatch_host_import(&host.ctx, &meta, iface, func, &[json!("AAAA1111")]);
            assert!(
                matches!(&reply, Err(ComponentImportError::Wit(e)) if e["tag"] == "unavailable"),
                "{iface}.{func}: {reply:?}"
            );
        }
    }

    #[test]
    fn reads_and_edits_answer_in_wit_shapes() {
        let mut host = Host::new("reads");
        host.grant(&[
            "library.read",
            "library.write",
            "library.trash",
            "library.files.read",
            "library.fulltext.read",
            "library.fulltext.write",
            "library.translate",
            "annotations.read",
            "annotations.write",
        ]);
        let tag = |name: &str, kind: &str| json!({ "name": name, "kind": kind });
        host.apply(json!([
            { "tag": "create-collection", "val": { "key": "COLL0001", "name": "Papers" } },
            paper("AAAA1111", "Normothermic perfusion"),
            pdf_of("ATT00001", "AAAA1111"),
            { "tag": "add-to-collection", "val": { "collection": "COLL0001", "items": ["AAAA1111"] } },
            { "tag": "add-tags", "val": { "items": ["AAAA1111"],
                "tags": [tag("liver", "manual"), tag("auto", "automatic")] } },
            { "tag": "remove-tags", "val": { "items": ["AAAA1111"], "tags": [tag("auto", "automatic")] } },
            { "tag": "update-item", "val": { "key": "AAAA1111", "patch": "{\"volume\":\"405\"}" } },
            { "tag": "trash-items", "val": ["AAAA1111"] },
            { "tag": "restore-items", "val": ["AAAA1111"] },
        ]))
        .unwrap();

        // library
        let libraries = host.call("library", "list-libraries", json!([])).unwrap();
        assert_eq!(libraries[0]["id"], 1);
        let query = json!({
            "scope": { "tag": "collection", "val": { "key": "COLL0001", "recursive": true } },
            "tags": ["liver"], "textMode": "everything", "fields": ["volume"],
            "expand": { "tags": true, "creators": true, "collections": true },
            "sort": [{ "field": "title", "ascending": true }], "limit": 0, "offset": 0,
        });
        let page = host.call("library", "query-items", json!([query])).unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["fields"], json!([["volume", "405"]]));
        assert_eq!(page["items"][0]["collections"], json!(["COLL0001"]));
        assert_eq!(page["items"][0]["tags"], json!([tag("liver", "manual")]));
        let keys = host.call("library", "query-keys", json!([query])).unwrap();
        assert_eq!(keys, json!(["AAAA1111"]));
        let got = host
            .call(
                "library",
                "get-items",
                json!([["AAAA1111", "ZZZZZZZZ"], { "includeChildren": true, "includeTrashed": false }]),
            )
            .unwrap();
        let item: Value = serde_json::from_str(got[0].as_str().unwrap()).unwrap();
        assert_eq!(item["volume"], "405");
        assert_eq!(item["children"][0]["key"], "ATT00001");
        assert_eq!(got[1], Value::Null);
        let children = host
            .call("library", "get-children", json!(["AAAA1111", false]))
            .unwrap();
        assert_eq!(children[0]["key"], "ATT00001");
        let collections = host
            .call("library", "list-collections", json!([null]))
            .unwrap();
        assert_eq!(collections[0]["name"], "Papers");
        assert_eq!(collections[0]["itemCount"], 1);
        let members = host
            .call("library", "get-collection-items", json!(["COLL0001", true]))
            .unwrap();
        assert_eq!(members, json!(["AAAA1111"]));
        let tags = host
            .call("library", "list-tags", json!([null, null]))
            .unwrap();
        assert_eq!(tags, json!([{ "name": "liver", "kind": "manual", "count": 1 }]));
        let fresh = host.call("library", "new-keys", json!([3])).unwrap();
        assert_eq!(fresh.as_array().unwrap().len(), 3);

        // fulltext and schema
        host.call("fulltext", "set-content", json!(["ATT00001", "Hepatology body text"]))
            .unwrap();
        let hits = host
            .call("fulltext", "search", json!(["hepatology", null, 0, 0]))
            .unwrap();
        assert_eq!(hits[0]["key"], "AAAA1111");
        let states = host
            .call("fulltext", "get-index-state", json!([["ATT00001", "AAAA1111"]]))
            .unwrap();
        assert_eq!(states, json!(["indexed", "unavailable"]));
        let schema = host.call("schema", "get-schema", json!([])).unwrap();
        let article = schema["itemTypes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "journalArticle")
            .unwrap();
        assert!(article["fields"].as_array().unwrap().iter().any(|f| f["name"] == "DOI"));

        // attachments
        host.attach_file("ATT00001");
        let best = host
            .call("attachments", "best-attachment", json!(["AAAA1111"]))
            .unwrap();
        assert_eq!(best, "ATT00001");
        let all = host
            .call("attachments", "best-attachments", json!(["AAAA1111"]))
            .unwrap();
        assert_eq!(all, json!(["ATT00001"]));
        let part = host
            .call("attachments", "read-file", json!(["ATT00001", { "$big": "5" }, 3]))
            .unwrap();
        assert_eq!(part, bytes_value(b"1.4"));
        let too_big = host
            .call("attachments", "read-file-all", json!(["ATT00001", { "$big": "4" }]))
            .unwrap_err();
        assert_eq!(too_big["tag"], "limit-exceeded");

        // annotations
        let draft = json!({
            "key": "ANNO0001", "kind": "highlight", "isExternal": false, "tags": [],
            "position": { "pageIndex": 0, "rects": [[1.0, 2.0, 3.0, 4.0]], "nextPageRects": [], "paths": [] },
        });
        let attachment = json!({ "library": 1, "key": "ATT00001" });
        host.call("annotations", "create-annotations", json!([attachment, [draft]]))
            .unwrap();
        let updated = host
            .call(
                "annotations",
                "update-annotations",
                json!([1, [{ "key": "ANNO0001", "kind": "underline", "comment": "changed" }]]),
            )
            .unwrap();
        assert_eq!(updated[0]["kind"], "underline");
        let found = host
            .call(
                "annotations",
                "get-annotations",
                json!([[{ "library": 1, "key": "ANNO0001" }, { "library": 1, "key": "ZZZZZZZZ" }]]),
            )
            .unwrap();
        assert_eq!(found[0]["comment"], "changed");
        assert_eq!(found[1], Value::Null);
        let refused = host
            .call(
                "library",
                "get-items",
                json!([["ANNO0001"], { "includeChildren": false, "includeTrashed": false }]),
            )
            .unwrap_err();
        assert_eq!(refused["tag"], "invalid-argument");
        let colors = host
            .call("annotations", "annotation-colors", json!([]))
            .unwrap();
        assert_eq!(colors[0]["hex"], "#ffd400");
        host.call("annotations", "remove-annotations", json!([1, ["ANNO0001"]]))
            .unwrap();
        let left = host
            .call("annotations", "list-annotations", json!([attachment]))
            .unwrap();
        assert_eq!(left, json!([]));

        let exporters = host
            .call("translate", "list-translators", json!(["exporter"]))
            .unwrap();
        assert!(exporters.as_array().unwrap().iter().any(|t| t["id"] == BIBTEX));
    }

    #[test]
    fn citations_format_in_wit_shapes() {
        let mut host = Host::new("cite");
        host.grant(&["library.write", "library.cite"]);
        let data = json!({
            "itemType": "journalArticle", "title": "Attention Is All You Need", "date": "2017",
            "creators": [{ "creatorType": "author", "firstName": "Ashish", "lastName": "Vaswani" }],
        });
        host.apply(json!([item("CITE0001", data)])).unwrap();

        let styles = host
            .call("cite", "list-styles", json!(["apa", false, 500, 0]))
            .unwrap();
        assert!(styles["styles"].as_array().unwrap().iter().any(|s| s["id"] == "apa"));
        let xml = host.call("cite", "get-style-xml", json!(["apa"])).unwrap();
        assert!(xml.as_str().unwrap().contains("<style"));
        for (mode, format) in [("citation", "text"), ("bibliography", "html")] {
            let request = json!({
                "items": [{ "key": "CITE0001", "suppressAuthor": false, "authorOnly": false }],
                "style": "apa", "mode": mode, "formats": { format: true },
            });
            let formatted = host.call("cite", "format", json!([request])).unwrap();
            assert!(formatted[format].as_str().unwrap().contains("Vaswani"), "{formatted}");
            assert_eq!(formatted["keys"], json!(["CITE0001"]));
        }
    }

    #[test]
    fn messages_dates_and_links_answer_in_wit_shapes() {
        let mut host = Host::new("services");
        let locale = host.dir.join("locale").join("en-US");
        fs::create_dir_all(&locale).unwrap();
        fs::write(
            locale.join("messages.ftl"),
            "hello-user = Hello, {$name}! You have { $count } papers.\n",
        )
        .unwrap();
        let hello = json!({ "id": "hello-user", "args": [
            { "name": "name", "value": { "tag": "text", "val": "Ada" } },
            { "name": "count", "value": { "tag": "integer", "val": { "$big": "42" } } },
        ] });
        let missing = json!({ "id": "nope", "args": [], "fallback": "Fallback" });
        let l10n = |func: &str, args: Value| host.call("l10n", func, args).unwrap();
        assert_eq!(l10n("locale", json!([])), "en-US");
        assert_eq!(l10n("format", json!([hello])), "Hello, Ada! You have 42 papers.");
        assert_eq!(l10n("format-many", json!([[missing]])), json!(["Fallback"]));
        assert_eq!(l10n("has-message", json!(["hello-user"])), true);
        assert_eq!(l10n("plugin-locales", json!([])), json!(["en-US"]));
        assert_eq!(
            l10n("format-date", json!([{ "$big": "86400000" }, "short", true])),
            "1970-01-02 00:00"
        );
        assert_eq!(l10n("format-number", json!([1.5, 2])), "1.50");

        let opened: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = Arc::clone(&opened);
        host.ctx = host.ctx.clone().with_shell_open_handler(move |url| {
            sink.lock().unwrap().push(url.to_owned());
            Ok(())
        });
        host.grant(&["shell.open-url"]);
        for url in ["https://doi.org/10.1000/test", "mailto:a@example.org"] {
            host.call("shell", "open-url", json!([url])).unwrap();
        }
        for url in ["file:///C:/Windows/System32/cmd.exe", "javascript:alert(1)"] {
            let error = host.call("shell", "open-url", json!([url])).unwrap_err();
            assert_eq!(error["tag"], "invalid-argument", "{url}");
        }
        assert_eq!(
            *opened.lock().unwrap(),
            ["https://doi.org/10.1000/test", "mailto:a@example.org"]
        );
    }

    #[test]
    fn every_guarded_call_is_refused_without_its_permission() {
        let host = Host::new("denied");
        let attachment = json!({ "library": 1, "key": "ATT00001" });
        let cite = json!({ "items": [], "style": "apa", "mode": "citation", "formats": { "text": true } });
        let export = json!({ "translator": BIBTEX, "items": [], "includeNotes": false });
        for (iface, func, args) in [
            ("library", "count-items", count_query("x")),
            ("attachments", "get-info", json!([["ATT00001"]])),
            ("attachments", "read-file-all", json!(["ATT00001", 10])),
            ("fulltext", "get-content", json!(["ATT00001"])),
            ("fulltext", "set-content", json!(["ATT00001", "x"])),
            ("cite", "get-style-xml", json!(["apa"])),
            ("cite", "format", json!([cite])),
            ("translate", "list-translators", json!(["exporter"])),
            ("translate", "import-text", json!([{ "text": "x" }])),
            ("translate", "export-items", json!([export])),
            ("annotations", "list-annotations", json!([attachment])),
            ("annotations", "remove-annotations", json!([1, []])),
            ("shell", "open-url", json!(["https://example.org"])),
            ("clipboard", "read", json!([])),
            ("clipboard", "write", json!([{}])),
        ] {
            let error = host.call(iface, func, args).unwrap_err();
            assert_eq!(error["tag"], "permission-denied", "{iface}.{func}: {error}");
        }
        let error = host.apply(json!([paper("AAAA1111", "x")])).unwrap_err();
        assert_eq!(error["error"]["tag"], "permission-denied");
    }

    #[test]
    fn requests_outside_the_granted_hosts_are_blocked() {
        let mut host = Host::new("hosts");
        host.grants.net_hosts = vec![
            "api.crossref.org".to_owned(),
            "http://127.0.0.1:23119".to_owned(),
        ];
        for url in [
            "https://evil.example/exfil",
            // Granted, and still refused: Zinc's and Zotero's ports.
            "http://127.0.0.1:23119/connector/ping",
            "http://localhost:23120/mcp",
            "http://127.0.0.1:8080/internal",
            "http://localhost:11434/api",
            "file:///etc/passwd",
        ] {
            let error = host.call("net", "send", json!([get(url)])).unwrap_err();
            assert_eq!(error["tag"], "blocked", "{url}: {error}");
        }
    }

    struct FixedResolver(&'static str);

    impl NetResolver for FixedResolver {
        fn resolve(&self, _host: &str) -> Result<Vec<String>, String> {
            Ok(vec![self.0.to_owned()])
        }
    }

    fn get(url: &str) -> Value {
        json!({ "method": "GET", "url": url, "headers": [], "redirect": "follow",
                "cookies": { "tag": "none" }, "bypassCache": false })
    }

    #[test]
    fn a_public_name_that_resolves_to_a_private_address_is_refused() {
        let hosts = vec!["api.example.org".to_owned()];
        for address in ["127.0.0.1", "10.0.0.5", "::1", "169.254.169.254"] {
            let request = get("https://api.example.org/v1");
            wit::check_args("net", "send", std::slice::from_ref(&request));
            let reply = send_plugin_request(&hosts, &request, &FixedResolver(address), false);
            let Err(ComponentImportError::Wit(error)) = reply else {
                panic!("{address}: {reply:?}");
            };
            wit::check_reply("net", "send", Err(&error));
            assert_eq!(error["tag"], "blocked", "{address}: {error}");
        }
    }

    /// A server on a granted local port answering every request with `response`.
    fn serve(response: String) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(response.as_bytes());
            }
        });
        port
    }

    #[test]
    fn a_redirect_to_an_address_that_was_not_granted_is_not_followed() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let hidden = target.local_addr().unwrap().port();
        for location in [
            format!("http://127.0.0.1:{hidden}/api/users/0/items"),
            "http://127.0.0.1:23119/api/users/0/items".to_owned(),
        ] {
            let port = serve(format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ));
            let hosts = vec![format!("http://127.0.0.1:{port}")];
            let request = get(&format!("http://127.0.0.1:{port}/start"));
            let reply = send_plugin_request(&hosts, &request, &SystemResolver::default(), false);
            assert_eq!(reply, Err(net_error("blocked", "net.hosts")), "{location}");
        }
        assert!(target.accept().is_err(), "the redirect target was contacted");

        // The granted server itself still answers, in the WIT shape.
        let port = serve(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_owned(),
        );
        let hosts = vec![format!("http://127.0.0.1:{port}")];
        let request = get(&format!("http://127.0.0.1:{port}/"));
        let reply = send_plugin_request(&hosts, &request, &SystemResolver::default(), false).unwrap();
        wit::check_reply("net", "send", Ok(&reply));
        assert_eq!(reply["body"], bytes_value(b"ok"));
    }
}
