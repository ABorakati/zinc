//! The browser library's connector saves, import, export and empty (`gpui-rs/crates/zn-gpui-web/extension/CONTRACT.md`).
//!
//! The extension's database worker runs these over its OPFS database. Everything here is plain Rust over
//! `SqlBackend` + `FsBackend` + a small `DbHost`, so the native tests below run it against SQLite on disk-less
//! memory and an in-memory file store. The `#[wasm_bindgen]` wrappers in `lib.rs` plug the JS-backed versions in.
//!
//! What it ports from the old TypeScript worker (`gpui-ui/web/browser-db`): `dispatch.ts` (connector saves, save
//! sessions kept in the library's `meta` table, the save-target rule), `import-run.ts` (import of a Zotero or Zinc
//! data folder), `export-zip.ts` and `empty-library.ts`.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde_json::{json, Value};
use zn_core::connector::handlers::{
    decode_rfc2047, is_busy_error, route_connector_api, ConnectorCtx, DisabledHttpBackend,
};
use zn_core::connector::session::{global_sessions, SerializedSession};
use zn_core::connector::sessions::{cancel_session, is_cancelled, session_items, trash_session};
use zn_core::connector::state::{global_state, is_valid_key_token, set_wasm_clock_ms};
use zn_core::connector::targets::{leave_group_selection, resolve_target, ResolvedTarget};
use zn_core::connector::ui::handle_ui_api_at;
use zn_core::db::keys::in_tx;
use zn_core::error::{CoreError, CoreResult};
use zn_core::extract::service::{extract_fulltext_with, ExtractOptions};
use zn_core::files::storage::secs_to_iso_utc;
use zn_core::http::json_response;
use zn_core::import::zotero::import_zotero_with_fs;
use zn_core::search::fts::rebuild_search_index;
use zn_core::traits::{Clock, FsBackend, SqlBackend, SqlValue};
use zn_core::types::{ApiRequest, ApiResponse};
use zn_core::websync::state::set_sync_mode_str;
use zn_core::websync::zip::{write_zip, ZipWriteEntry};

/// Where the core believes the library file is. Its folder decides where attachment files go: `<folder>/storage/<KEY>/<name>`.
pub const LIBRARY_PATH: &str = "/opfs/zinc/library.sqlite";
/// Attachment files of the browser library (the layout the core uses next to a library file).
pub const STORAGE_ROOT: &str = "/opfs/zinc/storage";
/// The temporary copy of a data folder being imported: `<kind>/<relative path>`.
pub const IMPORT_ROOT: &str = "/opfs/zinc/import";
/// What the extension sees as the "Zotero" version.
pub const ZOTERO_VERSION_HEADER: &str = "7.0.0-zotero-next";

/// Save target the user last picked in the connector's popup (`C<key>` or `L1`).
const META_TARGET: &str = "browserLastTarget";
/// The save sessions, kept so a session survives the offscreen document being closed.
const META_SESSIONS: &str = "browserSessions";
const SESSION_KEEP_MS: i64 = 30 * 60_000;
const BUSY_MESSAGE: &str = "The Zinc library is busy. Try again in a moment.";

/// Every connector method this module answers (the 16 of the core router; the save popup's three actions are separate).
const CONNECTOR_METHODS: [&str; 16] = [
    "ping",
    "getSelectedCollection",
    "saveItems",
    "saveSnapshot",
    "saveSingleFile",
    "saveAttachment",
    "saveStandaloneAttachment",
    "getRecognizedItem",
    "hasAttachmentResolvers",
    "saveAttachmentFromResolver",
    "updateSession",
    "delaySync",
    "import",
    "installStyle",
    "getClientHostnames",
    "proxies",
];

/// The tables that carry the user's data (the same list for both import sources). Everything else is this browser's own state.
const DATA_TABLES: [&str; 10] = [
    "collections",
    "items",
    "collection_items",
    "item_tags",
    "attachments",
    "annotations",
    "fulltext",
    "saved_searches",
    "duplicate_exclusions",
    "bbt_keys",
];
/// `meta` rows that belong to the library itself.
const META_KEEP: [&str; 2] = ["tagColors", "zotero_import_at"];
/// Rows moved per query when copying a table (keeps the biggest tables, `fulltext` and `items`, out of one huge result).
const COPY_PAGE: usize = 500;

/// Tables an emptied library loses, children first.
const EMPTY_TABLES: [&str; 13] = [
    "annotations",
    "fulltext",
    "view_state",
    "item_tags",
    "collection_items",
    "attachments",
    "duplicate_exclusions",
    "saved_searches",
    "bbt_keys",
    "websync_versions",
    "sync_outbox",
    "sync_base",
    "sync_conflicts",
];

// ---- hosts -------------------------------------------------------------------------------------

/// A second SQLite database the host opened for the import (the data folder's `zotero.sqlite` / `library.sqlite`, or a scratch one).
pub trait ScratchDb {
    fn sql(&self) -> &dyn SqlBackend;
}

/// What the import and export need from the JavaScript side besides SQL and files.
pub trait DbHost {
    /// Open the database file stored at `fs_path` in the file store, read-only in effect, as its own connection.
    fn open_image(&self, fs_path: &str) -> CoreResult<Box<dyn ScratchDb>>;
    /// A fresh, empty in-memory database.
    fn open_memory(&self) -> CoreResult<Box<dyn ScratchDb>>;
    /// The library's bytes as SQLite sees them right now (including changes of the transaction that is open).
    fn serialize_library(&self) -> CoreResult<Vec<u8>>;
}

/// The wall clock of one request: JavaScript passes `Date.now()` in, `wasm32` has no `SystemTime`.
pub struct BrowserClock(pub i64);

impl Clock for BrowserClock {
    fn now_ms(&self) -> i64 {
        self.0
    }

    fn now_iso(&self) -> String {
        secs_to_iso_utc(self.0.div_euclid(1000))
    }
}

/// What one request runs over.
pub struct Env<'a> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub now_ms: i64,
}

// ---- state shared by requests --------------------------------------------------------------------

/// Who set the collection saves go to last: the library tab (`POST /api/ui/selection`) or the connector's popup (`updateSession`).
static SELECTION_FROM_UI: AtomicBool = AtomicBool::new(false);
/// Attachments saved but not yet indexed for full-text search; the worker drains this after it has answered.
static PENDING_EXTRACTIONS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The last import's state, for `GET /api/browser/import/status`.
static IMPORT_STATE: Mutex<Option<Value>> = Mutex::new(None);

fn import_state() -> Value {
    IMPORT_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| json!({ "running": false, "phase": "idle" }))
}

fn set_import_state(v: Option<Value>) {
    *IMPORT_STATE.lock().unwrap_or_else(|e| e.into_inner()) = v;
}

// ---- small helpers -------------------------------------------------------------------------------

fn json_resp(status: u16, v: &Value) -> ApiResponse {
    json_response(status, v)
}

fn with_version(mut res: ApiResponse) -> ApiResponse {
    res.headers.insert(
        "X-Zotero-Version".to_owned(),
        ZOTERO_VERSION_HEADER.to_owned(),
    );
    res
}

fn core_error(e: &CoreError) -> ApiResponse {
    if is_busy_error(e) {
        with_version(json_resp(503, &json!({ "error": BUSY_MESSAGE })))
    } else {
        with_version(json_resp(500, &json!({ "error": e.to_string() })))
    }
}

/// A failed `/api/browser/*` request: its status and the message the library tab shows.
struct Fail {
    status: u16,
    message: String,
}

impl Fail {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl From<CoreError> for Fail {
    fn from(e: CoreError) -> Self {
        if is_busy_error(&e) {
            Self::new(503, BUSY_MESSAGE)
        } else {
            Self::new(500, e.to_string())
        }
    }
}

fn meta_get(db: &dyn SqlBackend, name: &str) -> Option<String> {
    let rows = db
        .query_rows(
            "SELECT value FROM meta WHERE name = ?",
            &[SqlValue::Text(name.to_owned())],
        )
        .ok()?;
    rows.first()?.get_str("value").map(str::to_owned)
}

fn meta_set(db: &dyn SqlBackend, name: &str, value: &str) -> CoreResult<()> {
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[
            SqlValue::Text(name.to_owned()),
            SqlValue::Text(value.to_owned()),
        ],
    )?;
    Ok(())
}

fn header<'a>(req: &'a ApiRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn has_table(db: &dyn SqlBackend, table: &str) -> bool {
    db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
        &[SqlValue::Text(table.to_owned())],
    )
    .is_ok_and(|rows| !rows.is_empty())
}

fn table_cols(db: &dyn SqlBackend, table: &str) -> Vec<String> {
    db.query_rows(&format!("PRAGMA table_info(\"{table}\")"), &[])
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| r.get_str("name").map(str::to_owned))
        .collect()
}

fn count_of(db: &dyn SqlBackend, sql: &str) -> i64 {
    db.query_rows(sql, &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get_i64("n")))
        .unwrap_or(0)
}

/// The sync triggers skip rows while `suppress` is set: these changes are not edits to send to zotero.org.
fn set_sync_suppress(db: &dyn SqlBackend, on: bool) -> CoreResult<()> {
    if !has_table(db, "sync_flags") {
        return Ok(());
    }
    if on {
        db.execute(
            "INSERT OR IGNORE INTO sync_flags(name) VALUES('suppress')",
            &[],
        )?;
    } else {
        db.execute("DELETE FROM sync_flags WHERE name = 'suppress'", &[])?;
    }
    Ok(())
}

fn base_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("")
}

/// The name of the folder a stored path sits in (`IMPK0001` for `.../storage/IMPK0001/Imp.pdf`), `None` for a bare file name.
fn parent_folder(p: &str) -> Option<&str> {
    let mut segs = p.rsplit(['/', '\\']).filter(|s| !s.is_empty());
    segs.next()?;
    segs.next()
}

/// Remove a file, or a whole folder (the file store's `remove_file` does both).
fn remove_tree(fs: &dyn FsBackend, path: &str) {
    let _ = fs.remove_file(path);
}

/// Every file under `dir/rel`, as paths relative to `dir`. A name that lists as a folder is walked, anything else is a file.
fn walk_files(fs: &dyn FsBackend, dir: &str, rel: &str, out: &mut Vec<String>) {
    let full = if rel.is_empty() {
        dir.to_owned()
    } else {
        format!("{dir}/{rel}")
    };
    let Ok(names) = fs.read_dir(&full) else {
        return;
    };
    for n in names {
        let r = if rel.is_empty() {
            n.clone()
        } else {
            format!("{rel}/{n}")
        };
        if fs.read_dir(&format!("{dir}/{r}")).is_ok() {
            walk_files(fs, dir, &r, out);
        } else {
            out.push(r);
        }
    }
}

fn copy_tree(fs: &dyn FsBackend, from: &str, to: &str) -> CoreResult<()> {
    fs.create_dir_all(to)?;
    for n in fs.read_dir(from)? {
        let f = format!("{from}/{n}");
        let t = format!("{to}/{n}");
        if fs.read_dir(&f).is_ok() {
            copy_tree(fs, &f, &t)?;
        } else {
            let bytes = fs.read_bytes(&f)?;
            fs.write_bytes(&t, &bytes)?;
        }
    }
    Ok(())
}

// ---- connector saves -----------------------------------------------------------------------------

fn is_session_mutating(method: &str) -> bool {
    matches!(
        method,
        "saveItems"
            | "saveSnapshot"
            | "saveSingleFile"
            | "saveAttachment"
            | "saveStandaloneAttachment"
            | "saveAttachmentFromResolver"
            | "updateSession"
            | "import"
    )
}

fn is_session_action(method: &str) -> bool {
    matches!(method, "sessionItems" | "trashSession" | "cancelSession")
}

fn is_session_reading(method: &str) -> bool {
    matches!(
        method,
        "saveSingleFile"
            | "saveAttachment"
            | "saveAttachmentFromResolver"
            | "updateSession"
            | "getRecognizedItem"
    )
}

fn is_selection_method(method: &str) -> bool {
    matches!(
        method,
        "getSelectedCollection"
            | "saveItems"
            | "saveSnapshot"
            | "saveStandaloneAttachment"
            | "import"
    )
}

fn is_attachment_creating_method(method: &str) -> bool {
    matches!(
        method,
        "saveSingleFile" | "saveAttachment" | "saveStandaloneAttachment"
    )
}

fn id_from_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The save session a request belongs to: the query (`sessionID`), the `X-Metadata` header, or a JSON body.
fn session_id_of(req: &ApiRequest) -> Option<String> {
    if let Some(s) = req
        .query
        .get("sessionID")
        .or_else(|| req.query.get("session"))
        .filter(|s| !s.is_empty())
    {
        return Some(s.clone());
    }
    if let Some(raw) = header(req, "x-metadata") {
        let decoded = decode_rfc2047(raw);
        if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&decoded) {
            if let Some(id) = m.get("sessionID").and_then(id_from_value) {
                return Some(id);
            }
        }
    }
    if let Some(body) = &req.body {
        // only a JSON object can name a session: a PDF body is not parsed
        if body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
            if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(body) {
                if let Some(id) = m.get("sessionID").and_then(id_from_value) {
                    return Some(id);
                }
            }
        }
    }
    None
}

/// Sessions live in memory; after the offscreen document was recreated, a call naming an unknown one reads the saved copy.
fn load_sessions_for(env: &Env<'_>, id: &str) {
    if global_sessions().get(id).is_some() {
        return;
    }
    let Some(raw) = meta_get(env.db, META_SESSIONS) else {
        return;
    };
    if let Ok(saved) = serde_json::from_str::<Vec<SerializedSession>>(&raw) {
        if !saved.is_empty() {
            global_sessions().import_all(saved);
        }
    }
}

fn save_sessions(env: &Env<'_>) {
    let cutoff = env.now_ms - SESSION_KEEP_MS;
    let live: Vec<SerializedSession> = global_sessions()
        .export_all()
        .into_iter()
        .filter(|s| s.created >= cutoff)
        .collect();
    if let Ok(text) = serde_json::to_string(&live) {
        let _ = meta_set(env.db, META_SESSIONS, &text);
    }
}

/// The collection the connector saves into: the library tab's own view while it is open, else the target last chosen in the popup, else My Library.
fn refresh_selection(env: &Env<'_>) {
    if SELECTION_FROM_UI.load(Ordering::Relaxed) {
        return;
    }
    let resolved =
        meta_get(env.db, META_TARGET).and_then(|last| resolve_target(env.db, Some(&last)).ok());
    let sel = match resolved {
        Some(ResolvedTarget::Ok {
            collection_key: Some(ck),
            ..
        }) => json!({ "kind": "collection", "key": ck }),
        _ => json!({ "kind": "library" }),
    };
    global_state().set_selection(&sel);
}

fn max_item_rowid(db: &dyn SqlBackend) -> i64 {
    db.query_rows("SELECT COALESCE(MAX(rowid), 0) AS m FROM items", &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get_i64("m")))
        .unwrap_or(0)
}

fn newly_created_attachments(db: &dyn SqlBackend, after_rowid: i64) -> Vec<String> {
    db.query_rows(
        "SELECT a.item_key FROM attachments a JOIN items i ON i.key = a.item_key WHERE i.rowid > ? AND a.path IS NOT NULL",
        &[SqlValue::Integer(after_rowid)],
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|r| r.get_str("item_key").map(str::to_owned))
    .collect()
}

fn session_action(env: &Env<'_>, req: &ApiRequest, method: &str) -> ApiResponse {
    let Some(id) = session_id_of(req) else {
        return with_version(json_resp(400, &json!({ "error": "sessionID required" })));
    };
    load_sessions_for(env, &id);
    let r = match method {
        "sessionItems" => session_items(env.db, &id),
        "trashSession" => trash_session(env.db, &id),
        _ => cancel_session(env.db, &id),
    };
    match r {
        Ok(res) => with_version(json_resp(res.status, &res.body)),
        Err(e) => core_error(&e),
    }
}

/// Answer a request from the connector (`/connector/<method>`) or the save target the library tab sets (`/api/ui/selection`, `/api/ui/reveal`).
/// `None` for anything else: the worker answers 404.
pub fn connector_request(env: &Env<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    set_wasm_clock_ms(env.now_ms);
    let path = req.path.split('?').next().unwrap_or(&req.path);

    if path == "/api/ui/selection" || path == "/api/ui/reveal" {
        let res = handle_ui_api_at(env.db, global_state(), req, env.now_ms)?;
        if path == "/api/ui/selection" && req.method == "POST" && res.status == 200 {
            SELECTION_FROM_UI.store(true, Ordering::Relaxed);
        }
        return Some(res);
    }

    let method = path.strip_prefix("/connector/")?;
    if is_session_action(method) {
        return Some(session_action(env, req, method));
    }
    if !CONNECTOR_METHODS.contains(&method) {
        return None;
    }

    // a save the user cancelled in the popup: its remaining calls are refused
    let sid = if is_session_mutating(method) {
        session_id_of(req)
    } else {
        None
    };
    if is_cancelled(sid.as_deref()) {
        return Some(with_version(json_resp(
            409,
            &json!({ "error": "SESSION_CANCELLED", "sessionID": sid }),
        )));
    }
    if is_session_reading(method) {
        if let Some(id) = session_id_of(req) {
            load_sessions_for(env, &id);
        }
    }
    if is_selection_method(method) {
        refresh_selection(env);
        leave_group_selection(env.db, global_state());
    }
    let before_rowid = if is_attachment_creating_method(method) {
        max_item_rowid(env.db)
    } else {
        0
    };

    let clock = BrowserClock(env.now_ms);
    let ctx = ConnectorCtx {
        db: env.db,
        fs: env.fs,
        http: &DisabledHttpBackend,
        state: global_state(),
        sessions: global_sessions(),
        db_file: Some(LIBRARY_PATH),
        storage_cfg: None,
        files_cfg: None,
        zotero_base: None,
        styles_dir: None,
        clock: Some(&clock),
        extra_integration_origins: None,
        find_full_text: None,
        recognize: None,
    };
    let res = route_connector_api(&ctx, req)?;

    if res.status == 201 && is_attachment_creating_method(method) {
        let keys = newly_created_attachments(env.db, before_rowid);
        PENDING_EXTRACTIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(keys);
    }

    if method == "updateSession" && res.status == 200 {
        // remember the target for the next save
        let target = req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
            .and_then(|v| v.get("target").and_then(Value::as_str).map(str::to_owned));
        if let Ok(ResolvedTarget::Ok { collection_key, .. }) =
            resolve_target(env.db, target.as_deref())
        {
            let next = match collection_key {
                Some(ck) => format!("C{ck}"),
                None => "L1".to_owned(),
            };
            let _ = meta_set(env.db, META_TARGET, &next);
            SELECTION_FROM_UI.store(false, Ordering::Relaxed);
        }
    }

    // cancelled while this call ran: what it just created goes to the Trash too
    if let Some(s) = sid.as_deref() {
        if is_cancelled(Some(s)) {
            let _ = trash_session(env.db, s);
        }
    }
    if is_session_mutating(method) {
        save_sessions(env);
    }
    Some(with_version(res))
}

fn is_indexable_content_type(ct: Option<&str>) -> bool {
    let lower = ct.unwrap_or("").to_ascii_lowercase();
    lower.contains("html") || lower.contains("pdf")
}

/// How many saved attachments still wait for full-text indexing.
pub fn pending_extractions() -> usize {
    PENDING_EXTRACTIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len()
}

/// Index the next saved attachment (PDF text through `hayro`, HTML through the HTML stripper) and answer how many are left.
/// A file that cannot be read is skipped: the save already succeeded.
pub fn extract_next(env: &Env<'_>) -> usize {
    let key = {
        let mut q = PENDING_EXTRACTIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return 0;
        }
        q.remove(0)
    };
    let ct = env
        .db
        .query_rows(
            "SELECT content_type FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.clone())],
        )
        .ok()
        .and_then(|rows| {
            rows.first()
                .and_then(|r| r.get_str("content_type").map(str::to_owned))
        });
    if is_indexable_content_type(ct.as_deref()) {
        let clock = BrowserClock(env.now_ms);
        let _ = extract_fulltext_with(
            env.db,
            env.fs,
            &clock,
            None,
            &key,
            ExtractOptions::default(),
        );
    }
    pending_extractions()
}

// ---- /api/browser/* ------------------------------------------------------------------------------

/// A path the tab sent: `<kind>/<segments>`, nothing that climbs out of the import folder.
fn safe_rel(p: Option<&String>) -> Result<String, Fail> {
    let Some(p) = p.filter(|s| !s.is_empty()) else {
        return Err(Fail::new(400, "path is required"));
    };
    let parts: Vec<&str> = p.split('/').collect();
    if parts.len() < 2
        || (parts[0] != "zotero" && parts[0] != "zinc")
        || parts.iter().any(|s| {
            s.is_empty() || *s == "." || *s == ".." || s.contains('\\') || s.contains('\0')
        })
    {
        return Err(Fail::new(400, "malformed path"));
    }
    Ok(parts.join("/"))
}

fn body_json(req: &ApiRequest) -> Value {
    serde_json::from_slice(req.body.as_deref().unwrap_or(&[])).unwrap_or(Value::Null)
}

/// Copy the rows of `src` into `dst` (one transaction, sync triggers off): the columns both have, so a library from an older or newer schema still goes in.
fn copy_rows(src: &dyn SqlBackend, dst: &dyn SqlBackend) -> CoreResult<BTreeMap<String, usize>> {
    in_tx(dst, || {
        dst.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        set_sync_suppress(dst, true)?;
        let mut copied = BTreeMap::new();
        for t in DATA_TABLES {
            if !has_table(src, t) || !has_table(dst, t) {
                continue;
            }
            let have: Vec<String> = table_cols(dst, t);
            let cols: Vec<String> = table_cols(src, t)
                .into_iter()
                .filter(|c| have.contains(c))
                .collect();
            if cols.is_empty() {
                continue;
            }
            let list = cols
                .iter()
                .map(|c| format!("\"{c}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let insert = format!(
                "INSERT OR IGNORE INTO \"{t}\" ({list}) VALUES ({})",
                vec!["?"; cols.len()].join(", ")
            );
            let mut n = 0usize;
            let mut offset = 0usize;
            loop {
                let rows = src.query_rows(
                    &format!("SELECT {list} FROM \"{t}\" LIMIT {COPY_PAGE} OFFSET {offset}"),
                    &[],
                )?;
                for row in &rows {
                    let params: Vec<SqlValue> = cols
                        .iter()
                        .map(|c| row.get(c).cloned().unwrap_or(SqlValue::Null))
                        .collect();
                    dst.execute(&insert, &params)?;
                    n += 1;
                }
                if rows.len() < COPY_PAGE {
                    break;
                }
                offset += rows.len();
            }
            copied.insert(t.to_owned(), n);
        }

        // group libraries (the rows of `libraries` other than My Library): so a group's items have somewhere to belong
        if has_table(src, "libraries") && has_table(dst, "libraries") {
            let have: Vec<String> = table_cols(dst, "libraries");
            let cols: Vec<String> = table_cols(src, "libraries")
                .into_iter()
                .filter(|c| have.contains(c) && !c.ends_with("version"))
                .collect();
            if !cols.is_empty() {
                let list = cols
                    .iter()
                    .map(|c| format!("\"{c}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                let insert = format!(
                    "INSERT OR IGNORE INTO libraries ({list}) VALUES ({})",
                    vec!["?"; cols.len()].join(", ")
                );
                for row in
                    src.query_rows(&format!("SELECT {list} FROM libraries WHERE id <> 1"), &[])?
                {
                    let params: Vec<SqlValue> = cols
                        .iter()
                        .map(|c| row.get(c).cloned().unwrap_or(SqlValue::Null))
                        .collect();
                    dst.execute(&insert, &params)?;
                }
            }
        }
        if has_table(src, "meta") {
            for name in META_KEEP {
                if let Some(v) = meta_get(src, name) {
                    meta_set(dst, name, &v)?;
                }
            }
        }
        set_sync_suppress(dst, false)?;
        Ok(copied)
    })
}

/// Imported files: an attachment row that keeps a file (`imported_file` / `imported_url`) is pointed at `<STORAGE_ROOT>/<KEY>/<name>`, and the
/// folder `<KEY>/` moves there (it may hold more than the one file: a snapshot's assets, the full-text cache). A row whose file was not in the
/// folder keeps its old path: the item shows no file, as in the app. Returns (folders moved, files missing, linked files).
fn relocate_files(
    env: &Env<'_>,
    imported: &dyn SqlBackend,
    from: &str,
) -> CoreResult<(usize, usize, usize)> {
    let rows = imported.query_rows("SELECT item_key, link_mode, path FROM attachments", &[])?;
    let mut missing = 0usize;
    let mut linked = 0usize;
    // (attachment key, folder under `storage/`, new path)
    let mut set: Vec<(String, String, String)> = Vec::new();
    for r in &rows {
        let Some(key) = r.get_str("item_key") else {
            continue;
        };
        match r.get_str("link_mode").unwrap_or("") {
            "linked_file" => {
                linked += 1;
                continue;
            }
            "imported_file" | "imported_url" => {}
            _ => continue,
        }
        let stored = r.get_str("path").unwrap_or("");
        let name = base_name(stored);
        // The folder the row names (`.../storage/<KEY>/<name>`, as the export writes it) comes first; a row that names none, or whose folder
        // is not in the copy, uses the attachment's own key.
        let folder = [parent_folder(stored), Some(key)]
            .into_iter()
            .flatten()
            .find(|f| {
                is_valid_key_token(f)
                    && !name.is_empty()
                    && name != "."
                    && name != ".."
                    && env.fs.exists(&format!("{from}/storage/{f}/{name}"))
            });
        let Some(folder) = folder else {
            missing += 1;
            continue;
        };
        set.push((
            key.to_owned(),
            folder.to_owned(),
            format!("{STORAGE_ROOT}/{folder}/{name}"),
        ));
    }

    env.fs.create_dir_all(STORAGE_ROOT)?;
    let mut moved = 0usize;
    for (_, folder, _) in &set {
        let target = format!("{STORAGE_ROOT}/{folder}");
        if env.fs.exists(&target) {
            // a folder the library already has for that key: left alone
            continue;
        }
        copy_tree(env.fs, &format!("{from}/storage/{folder}"), &target)?;
        moved += 1;
    }
    in_tx(env.db, || {
        set_sync_suppress(env.db, true)?;
        for (key, _, path) in &set {
            env.db.execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[SqlValue::Text(path.clone()), SqlValue::Text(key.clone())],
            )?;
        }
        set_sync_suppress(env.db, false)
    })?;
    Ok((moved, missing, linked))
}

fn run_import(env: &Env<'_>, host: &dyn DbHost, kind: &str) -> Result<Value, Fail> {
    let occupied = count_of(
        env.db,
        "SELECT (SELECT count(*) FROM items) + (SELECT count(*) FROM collections) AS n",
    );
    if occupied > 0 {
        return Err(Fail::new(
            409,
            "The library already has items. Import is for an empty library.",
        ));
    }
    let dir = format!("{IMPORT_ROOT}/{kind}");
    let main_name = if kind == "zotero" {
        "zotero.sqlite"
    } else {
        "library.sqlite"
    };
    let main = format!("{dir}/{main_name}");
    if !env.fs.exists(&main) {
        return Err(Fail::new(400, format!("{main_name} was not sent")));
    }

    set_import_state(Some(json!({
        "running": true,
        "phase": "snapshot",
        "message": "Reading the database",
    })));
    let outcome = (|| -> Result<Value, Fail> {
        let src = host.open_image(&main)?;
        let mut warnings: Vec<String> = Vec::new();
        let relocated = if kind == "zotero" {
            let out = host.open_memory()?;
            let report = import_zotero_with_fs(
                src.sql(),
                out.sql(),
                env.fs,
                &format!("{dir}/storage"),
                None,
                None,
                true,
                &BrowserClock(env.now_ms).now_iso(),
            )?;
            for (reason, n) in &report.skipped {
                warnings.push(format!("{n} skipped: {reason}"));
            }
            copy_rows(out.sql(), env.db)?;
            relocate_files(env, out.sql(), &dir)?
        } else {
            copy_rows(src.sql(), env.db)?;
            relocate_files(env, src.sql(), &dir)?
        };
        // the scratch connections are closed before the search index is rebuilt
        drop(src);
        rebuild_search_index(env.db)?;
        Ok(json!({
            "kind": kind,
            "items": count_of(env.db, "SELECT count(*) AS n FROM items"),
            "topLevelItems": count_of(env.db, "SELECT count(*) AS n FROM items WHERE parent_key IS NULL OR parent_key = ''"),
            "collections": count_of(env.db, "SELECT count(*) AS n FROM collections"),
            "attachments": count_of(env.db, "SELECT count(*) AS n FROM attachments"),
            "annotations": count_of(env.db, "SELECT count(*) AS n FROM annotations"),
            "fileFolders": relocated.0,
            "missingFiles": relocated.1,
            "linkedFiles": relocated.2,
            "warnings": warnings,
        }))
    })();

    match outcome {
        Ok(result) => {
            remove_tree(env.fs, IMPORT_ROOT);
            set_import_state(Some(json!({
                "running": false,
                "phase": "done",
                "result": result,
            })));
            Ok(result)
        }
        Err(e) => {
            set_import_state(Some(json!({
                "running": false,
                "phase": "failed",
                "error": e.message,
            })));
            Err(e)
        }
    }
}

/// Empty the library after it was moved into the Zinc app (`POST /api/browser/empty {confirm: true}`). Every item, collection, tag, note,
/// annotation and full-text row goes, with the attachment files and the search index. Nothing goes to zotero.org: the sync triggers are
/// held off (the same `suppress` flag a pull uses), the outbox is cleared and zotero.org sync of this browser is switched off.
fn empty_library(env: &Env<'_>) -> CoreResult<Value> {
    let items = count_of(env.db, "SELECT count(*) AS n FROM items");
    let collections = count_of(env.db, "SELECT count(*) AS n FROM collections");
    // stop zotero.org sync first, so it cannot pull while the rows are going
    let _ = set_sync_mode_str(env.db, "off");

    in_tx(env.db, || {
        env.db.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        set_sync_suppress(env.db, true)?;
        for t in EMPTY_TABLES {
            if has_table(env.db, t) {
                env.db.execute(&format!("DELETE FROM \"{t}\""), &[])?;
            }
        }
        env.db
            .execute("DELETE FROM items WHERE parent_key IS NOT NULL", &[])?;
        env.db.execute("DELETE FROM items", &[])?;
        env.db
            .execute("DELETE FROM collections WHERE parent_key IS NOT NULL", &[])?;
        env.db.execute("DELETE FROM collections", &[])?;
        set_sync_suppress(env.db, false)
    })?;
    // the triggers have run for the deletes above; rebuild the indexes from nothing to be sure they are empty
    rebuild_search_index(env.db)?;

    let files = env.fs.exists(STORAGE_ROOT);
    if files {
        remove_tree(env.fs, STORAGE_ROOT);
    }
    Ok(json!({
        "ok": true,
        "items": items,
        "collections": collections,
        "files": files,
        "signedOut": false,
    }))
}

/// Answer `/api/browser/import/*` and `/api/browser/empty` (`GET /api/browser/export` is `export_library_zip`; `GET /api/browser/state` is the worker's).
pub fn browser_api(env: &Env<'_>, host: &dyn DbHost, req: &ApiRequest) -> ApiResponse {
    set_wasm_clock_ms(env.now_ms);
    let path = req.path.split('?').next().unwrap_or("");
    let route = path
        .strip_prefix("/api/browser")
        .unwrap_or("")
        .trim_end_matches('/');

    let result: Result<ApiResponse, Fail> = match (req.method.as_str(), route) {
        ("PUT", "/import/file") => safe_rel(req.query.get("path")).and_then(|rel| {
            let bytes = req.body.as_deref().unwrap_or(&[]);
            env.fs
                .write_bytes(&format!("{IMPORT_ROOT}/{rel}"), bytes)
                .map(|()| json_resp(200, &json!({ "ok": true, "size": bytes.len() })))
                .map_err(Fail::from)
        }),
        ("GET", "/import/status") => Ok(json_resp(200, &import_state())),
        ("DELETE", "/import") => {
            remove_tree(env.fs, IMPORT_ROOT);
            set_import_state(None);
            Ok(json_resp(200, &json!({ "ok": true })))
        }
        ("POST", "/import/run") => {
            let body = body_json(req);
            match body.get("kind").and_then(Value::as_str) {
                Some(kind @ ("zotero" | "zinc")) => {
                    run_import(env, host, kind).map(|v| json_resp(200, &v))
                }
                _ => Err(Fail::new(400, "kind must be \"zotero\" or \"zinc\"")),
            }
        }
        ("POST", "/empty") => {
            if body_json(req).get("confirm") != Some(&Value::Bool(true)) {
                Err(Fail::new(400, "confirm: true is required"))
            } else {
                empty_library(env)
                    .map(|v| json_resp(200, &v))
                    .map_err(Fail::from)
            }
        }
        _ => Ok(json_resp(404, &json!({ "error": "not found" }))),
    };
    match result {
        Ok(res) => res,
        Err(f) => json_resp(f.status, &json!({ "error": f.message })),
    }
}

/// What the zip of an exported library holds, for `X-Zinc-Export`.
fn export_summary_text(summary: &Value) -> String {
    serde_json::to_string(summary).unwrap_or_default()
}

/// The browser library as one zip: `library.sqlite` plus `storage/<KEY>/<file>` for every attachment folder in the file store.
///
/// In the copy of the database the attachment paths are rewritten from this browser's own `/opfs/zinc/storage/<KEY>/<name>` to
/// `attachments:storage/<KEY>/<name>`, Zinc's relative form, so they mean something outside the browser: unzip, keep `library.sqlite`
/// and `storage/` together, and set that folder as the attachment base folder. The rewrite is made inside a transaction that is rolled
/// back right after the bytes were taken, so the live library keeps its paths. Returns the zip and a summary.
pub fn export_library_zip(env: &Env<'_>, host: &dyn DbHost) -> CoreResult<(Vec<u8>, String)> {
    let prefix = format!("{STORAGE_ROOT}/");
    let like = format!("{prefix}%");

    // the original-case names of the files the library points at (for a file store that predates case-preserving names)
    let mut names: HashMap<String, String> = HashMap::new();
    for r in env.db.query_rows(
        "SELECT path FROM attachments WHERE path LIKE ?",
        &[SqlValue::Text(like.clone())],
    )? {
        if let Some(p) = r.get_str("path") {
            if let Some(rel) = p.get(prefix.len()..) {
                names.insert(rel.to_lowercase(), rel.to_owned());
            }
        }
    }

    env.db.begin_transaction()?;
    let taken = (|| -> CoreResult<(Vec<u8>, i64, i64, i64)> {
        set_sync_suppress(env.db, true)?;
        env.db.execute(
            "UPDATE attachments SET path = 'attachments:storage/' || substr(path, ?) WHERE path LIKE ?",
            &[
                SqlValue::Integer(prefix.len() as i64 + 1),
                SqlValue::Text(like.clone()),
            ],
        )?;
        let items = count_of(env.db, "SELECT count(*) AS n FROM items");
        let collections = count_of(env.db, "SELECT count(*) AS n FROM collections");
        let attachments = count_of(env.db, "SELECT count(*) AS n FROM attachments");
        let bytes = host.serialize_library()?;
        Ok((bytes, items, collections, attachments))
    })();
    // the copy is taken: the live library goes back to what it was
    let _ = env.db.rollback();
    let (database, items, collections, attachments) = taken?;

    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut rels = Vec::new();
    walk_files(env.fs, STORAGE_ROOT, "", &mut rels);
    let mut file_bytes = 0usize;
    for rel in rels {
        let lower = rel.to_lowercase();
        let key = rel.split('/').next().unwrap_or("");
        // the file store keeps the case it was written with; a library from before that is all lower-case, so fall back to the rows' spelling
        let orig = if rel != lower {
            rel.clone()
        } else {
            names.get(&lower).cloned().unwrap_or_else(|| {
                format!(
                    "{}/{}",
                    key.to_uppercase(),
                    rel.get(key.len() + 1..).unwrap_or("")
                )
            })
        };
        let bytes = env.fs.read_bytes(&format!("{STORAGE_ROOT}/{rel}"))?;
        file_bytes += bytes.len();
        files.push((format!("storage/{orig}"), bytes));
    }

    let readme = [
        "A Zinc library exported from the browser.",
        "",
        "library.sqlite   the library (items, collections, tags, notes, annotations).",
        "storage/         the attachment files, one folder per attachment: storage/<KEY>/<file>.",
        "",
        "Attachment paths in library.sqlite are relative (attachments:storage/<KEY>/<file>). To use the library in the Zinc desktop app, keep",
        "library.sqlite and storage/ in one folder and set that folder as the attachment base folder (Settings > Files and folders).",
        "To bring it back into a browser, use Import a Zotero or Zinc data folder on the welcome screen of an empty library.",
        "",
    ]
    .join("\n");

    let mut entries: Vec<ZipWriteEntry<'_>> = Vec::with_capacity(files.len() + 2);
    entries.push(ZipWriteEntry {
        name: "library.sqlite",
        data: &database,
        deflate: true,
    });
    // attachments are mostly PDFs, EPUBs and images: already compressed
    for (name, bytes) in &files {
        entries.push(ZipWriteEntry {
            name,
            data: bytes,
            deflate: false,
        });
    }
    entries.push(ZipWriteEntry {
        name: "README.txt",
        data: readme.as_bytes(),
        deflate: true,
    });
    let zip = write_zip(&entries)?;

    let summary = json!({
        "items": items,
        "collections": collections,
        "attachments": attachments,
        "files": files.len(),
        "fileBytes": file_bytes,
        "databaseBytes": database.len(),
    });
    Ok((zip, export_summary_text(&summary)))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::MutexGuard;

    use serde_json::Map;
    use zn_core::db::items::{create_item, CreateItemOptions};
    use zn_core::db::rusqlite_backend::RusqliteBackend;
    use zn_core::websync::zip::{read_zip_with_limits, ZipLimits};

    use super::*;

    /// Connector state, sessions and the pending queue are process-wide: the tests of this module run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        global_sessions().clear();
        zn_core::connector::sessions::reset_cancelled();
        SELECTION_FROM_UI.store(false, Ordering::Relaxed);
        PENDING_EXTRACTIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        set_import_state(None);
        guard
    }

    /// A file store in memory with the semantics of the browser's: a folder lists its entries, a file does not list, removing a folder removes what is in it.
    #[derive(Default)]
    struct MemFs {
        files: RefCell<BTreeMap<String, Vec<u8>>>,
        dirs: RefCell<BTreeSet<String>>,
    }

    impl MemFs {
        fn add_parents(&self, path: &str) {
            let mut dirs = self.dirs.borrow_mut();
            let mut at = 1;
            while let Some(i) = path[at..].find('/') {
                dirs.insert(path[..at + i].to_owned());
                at += i + 1;
            }
        }

        fn put(&self, path: &str, bytes: &[u8]) {
            self.write_bytes(path, bytes).unwrap();
        }

        fn names(&self) -> Vec<String> {
            self.files.borrow().keys().cloned().collect()
        }
    }

    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.files
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io(format!("no such file: {path}")))
        }

        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.add_parents(path);
            self.files
                .borrow_mut()
                .insert(path.to_owned(), data.to_vec());
            Ok(())
        }

        fn exists(&self, path: &str) -> bool {
            self.files.borrow().contains_key(path) || self.dirs.borrow().contains(path)
        }

        fn remove_file(&self, path: &str) -> CoreResult<()> {
            let under = format!("{path}/");
            self.files
                .borrow_mut()
                .retain(|k, _| k != path && !k.starts_with(&under));
            self.dirs
                .borrow_mut()
                .retain(|k| k != path && !k.starts_with(&under));
            Ok(())
        }

        fn create_dir_all(&self, path: &str) -> CoreResult<()> {
            self.add_parents(&format!("{path}/x"));
            Ok(())
        }

        fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
            if !self.dirs.borrow().contains(path) {
                return Err(CoreError::Io(format!("not a folder: {path}")));
            }
            let under = format!("{path}/");
            let mut out = BTreeSet::new();
            for k in self.files.borrow().keys().chain(self.dirs.borrow().iter()) {
                if let Some(rest) = k.strip_prefix(&under) {
                    out.insert(rest.split('/').next().unwrap_or("").to_owned());
                }
            }
            Ok(out.into_iter().collect())
        }

        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.read_bytes(path).map(|b| b.len() as u64)
        }
    }

    struct Scratch(RusqliteBackend);

    impl ScratchDb for Scratch {
        fn sql(&self) -> &dyn SqlBackend {
            &self.0
        }
    }

    /// Hands out the databases a test registered; `serialize_library` answers the rows of `attachments` as they are at that moment.
    struct TestHost<'a> {
        library: &'a RusqliteBackend,
        images: RefCell<HashMap<String, RusqliteBackend>>,
    }

    impl DbHost for TestHost<'_> {
        fn open_image(&self, fs_path: &str) -> CoreResult<Box<dyn ScratchDb>> {
            self.images
                .borrow_mut()
                .remove(fs_path)
                .map(|db| Box::new(Scratch(db)) as Box<dyn ScratchDb>)
                .ok_or_else(|| CoreError::Io(format!("no database image at {fs_path}")))
        }

        fn open_memory(&self) -> CoreResult<Box<dyn ScratchDb>> {
            Ok(Box::new(Scratch(RusqliteBackend::open_in_memory()?)))
        }

        fn serialize_library(&self) -> CoreResult<Vec<u8>> {
            let paths: Vec<String> = self
                .library
                .query_rows("SELECT path FROM attachments ORDER BY path", &[])?
                .iter()
                .filter_map(|r| r.get_str("path").map(str::to_owned))
                .collect();
            Ok(serde_json::to_vec(&paths).unwrap())
        }
    }

    fn library() -> RusqliteBackend {
        RusqliteBackend::open_library(":memory:").unwrap()
    }

    fn host(db: &RusqliteBackend) -> TestHost<'_> {
        TestHost {
            library: db,
            images: RefCell::new(HashMap::new()),
        }
    }

    fn req(method: &str, path: &str, json_body: Option<Value>) -> ApiRequest {
        let mut headers = BTreeMap::new();
        headers.insert("X-Zotero-Connector-API-Version".to_owned(), "3".to_owned());
        headers.insert("X-Zotero-Version".to_owned(), "5.0.0".to_owned());
        let body = json_body.map(|v| {
            headers.insert("Content-Type".to_owned(), "application/json".to_owned());
            serde_json::to_vec(&v).unwrap()
        });
        let (path, query) = match path.split_once('?') {
            Some((p, q)) => (
                p.to_owned(),
                q.split('&')
                    .filter_map(|kv| kv.split_once('='))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect(),
            ),
            None => (path.to_owned(), BTreeMap::new()),
        };
        ApiRequest {
            method: method.to_owned(),
            path,
            query,
            headers,
            body,
        }
    }

    fn env<'a>(db: &'a RusqliteBackend, fs: &'a MemFs) -> Env<'a> {
        Env {
            db,
            fs,
            // the session clock of the connector is the real one on native builds, so the items' dates must agree with it
            now_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
        }
    }

    fn article(title: &str) -> Value {
        json!({
            "id": "item1",
            "itemType": "journalArticle",
            "title": title,
            "creators": [{ "firstName": "Jane", "lastName": "Smith", "creatorType": "author" }],
            "date": "2023-11-02",
            "url": "https://example.org/paper",
            "attachments": [],
        })
    }

    fn top_keys(db: &dyn SqlBackend, title: &str) -> Vec<String> {
        db.query_rows(
            "SELECT key FROM items WHERE title = ? AND parent_key IS NULL AND deleted = 0",
            &[SqlValue::Text(title.to_owned())],
        )
        .unwrap()
        .iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect()
    }

    fn insert_article(db: &dyn SqlBackend, title: &str) -> String {
        let mut data = Map::new();
        data.insert("itemType".into(), Value::String("journalArticle".into()));
        data.insert("title".into(), Value::String(title.to_owned()));
        let created = create_item(db, &data, None, CreateItemOptions::default()).unwrap();
        created.data["key"].as_str().unwrap().to_owned()
    }

    /// An article with one stored PDF whose row points at `path`.
    fn insert_article_with_pdf(db: &dyn SqlBackend, title: &str, path: &str) -> (String, String) {
        let parent = insert_article(db, title);
        let mut data = Map::new();
        data.insert("itemType".into(), Value::String("attachment".into()));
        data.insert("title".into(), Value::String("PDF".into()));
        data.insert("parentItem".into(), Value::String(parent.clone()));
        data.insert("linkMode".into(), Value::String("imported_file".into()));
        data.insert(
            "contentType".into(),
            Value::String("application/pdf".into()),
        );
        let created = create_item(db, &data, None, CreateItemOptions::default()).unwrap();
        let att = created.data["key"].as_str().unwrap().to_owned();
        db.execute(
            "UPDATE attachments SET path = ? WHERE item_key = ?",
            &[SqlValue::Text(path.to_owned()), SqlValue::Text(att.clone())],
        )
        .unwrap();
        (parent, att)
    }

    fn attachment_path(db: &dyn SqlBackend, key: &str) -> String {
        db.query_rows(
            "SELECT path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap()[0]
            .get_str("path")
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_save_stays_in_my_library_while_a_group_is_open() {
        let _g = serial();
        let db = library();
        db.execute_batch(
            "INSERT INTO libraries(id, type, group_id, name, editable, files_editable) VALUES(2, 'group', 98, 'Lab', 1, 1);
             INSERT INTO collections(key, name, library_id) VALUES('GROUPCO1', 'Papers', 2);",
        )
        .unwrap();
        let fs = MemFs::default();
        let e = env(&db, &fs);
        let open = json!({ "kind": "collection", "key": "GROUPCO1" });
        assert_eq!(connector_request(&e, &req("POST", "/api/ui/selection", Some(open))).unwrap().status, 200);
        let save = json!({ "sessionID": "BR-G1", "items": [article("Kept private")] });
        assert_eq!(connector_request(&e, &req("POST", "/connector/saveItems", Some(save))).unwrap().status, 201);
        let rows = db.query_rows("SELECT library_id FROM items WHERE title = 'Kept private'", &[]).unwrap();
        assert_eq!(rows[0].get_i64("library_id"), Some(1));
        SELECTION_FROM_UI.store(false, Ordering::Relaxed);
    }

    #[test]
    fn save_items_creates_the_item_and_keeps_the_session_in_the_library() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);

        let res = connector_request(
            &e,
            &req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "BR-S1", "items": [article("Browser saved paper")] })),
            ),
        )
        .expect("saveItems is answered");
        assert_eq!(res.status, 201);
        assert_eq!(
            res.headers.get("X-Zotero-Version").map(String::as_str),
            Some(ZOTERO_VERSION_HEADER)
        );
        assert_eq!(top_keys(&db, "Browser saved paper").len(), 1);

        // the session was written to the library's meta table, so it outlives the process
        let saved: Vec<SerializedSession> =
            serde_json::from_str(&meta_get(&db, META_SESSIONS).expect("sessions saved")).unwrap();
        assert!(saved.iter().any(|s| s.id == "BR-S1" && !s.items.is_empty()));

        // after the in-memory sessions are gone (the offscreen document was recreated), the popup still lists the save
        global_sessions().clear();
        let listed = connector_request(
            &e,
            &req("POST", "/connector/sessionItems?sessionID=BR-S1", None),
        )
        .unwrap();
        assert_eq!(listed.status, 200);
        let body: Value = serde_json::from_slice(&listed.body).unwrap();
        assert_eq!(body["items"][0]["title"], "Browser saved paper");

        // the same session ID cannot start a second save
        let dup = connector_request(
            &e,
            &req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "BR-S1", "items": [article("Other")] })),
            ),
        )
        .unwrap();
        assert_eq!(dup.status, 409);
    }

    #[test]
    fn save_snapshot_and_single_file_store_the_page_in_the_file_store() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);

        let snap = connector_request(
            &e,
            &req(
                "POST",
                "/connector/saveSnapshot",
                Some(json!({ "sessionID": "BR-W1", "url": "https://example.org/a/page", "title": "A saved page" })),
            ),
        )
        .unwrap();
        assert_eq!(snap.status, 201);
        let keys = top_keys(&db, "A saved page");
        assert_eq!(keys.len(), 1, "a webpage item was created");

        let single = connector_request(
            &e,
            &req(
                "POST",
                "/connector/saveSingleFile",
                Some(json!({
                    "sessionID": "BR-W1",
                    "url": "https://example.org/a/page",
                    "snapshotContent": "<html><body><p>Axolotl in the page</p></body></html>",
                })),
            ),
        )
        .unwrap();
        assert_eq!(single.status, 201);

        // the file is in the durable store under <library folder>/storage/<KEY>/
        let stored: Vec<String> = fs
            .names()
            .into_iter()
            .filter(|n| n.starts_with(&format!("{STORAGE_ROOT}/")) && n.ends_with(".html"))
            .collect();
        assert_eq!(stored.len(), 1, "files: {:?}", fs.names());
        assert!(fs.read_bytes(&stored[0]).unwrap().starts_with(b"<html>"));

        // the page text is indexed after the answer went out, one attachment at a time
        assert_eq!(pending_extractions(), 1);
        assert_eq!(extract_next(&e), 0);
        let text = db
            .query_rows("SELECT content FROM fulltext", &[])
            .unwrap()
            .iter()
            .filter_map(|r| r.get_str("content").map(str::to_owned))
            .collect::<Vec<_>>();
        assert_eq!(text.len(), 1);
        assert!(text[0].contains("Axolotl in the page"));
    }

    #[test]
    fn save_attachment_stores_the_upload_and_a_broken_pdf_does_not_fail_the_save() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);

        connector_request(
            &e,
            &req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "BR-A1", "items": [article("Paper with a PDF")] })),
            ),
        )
        .unwrap();
        let meta = json!({
            "id": "att1",
            "url": "https://example.org/x.pdf",
            "contentType": "application/pdf",
            "parentItemID": "item1",
            "title": "Full Text PDF",
        });
        let mut att = req("POST", "/connector/saveAttachment?sessionID=BR-A1", None);
        att.headers
            .insert("Content-Type".into(), "application/pdf".into());
        att.headers.insert("X-Metadata".into(), meta.to_string());
        att.body = Some(b"%PDF-1.4\nnot really a pdf\n%%EOF\n".to_vec());
        let res = connector_request(&e, &att).unwrap();
        assert_eq!(res.status, 201);

        let pdf_rows = db
            .query_rows(
                "SELECT item_key, path FROM attachments WHERE content_type = 'application/pdf'",
                &[],
            )
            .unwrap();
        assert_eq!(pdf_rows.len(), 1);
        let path = pdf_rows[0].get_str("path").unwrap();
        assert!(path.starts_with(&format!("{STORAGE_ROOT}/")), "{path}");
        assert_eq!(
            fs.read_bytes(path).unwrap(),
            b"%PDF-1.4\nnot really a pdf\n%%EOF\n"
        );

        // unreadable PDF: indexing is skipped, the queue still drains
        assert_eq!(pending_extractions(), 1);
        assert_eq!(extract_next(&e), 0);
        assert_eq!(
            count_of(&db, "SELECT count(*) AS n FROM fulltext"),
            0,
            "nothing indexed for a broken PDF"
        );
    }

    #[test]
    fn update_session_remembers_the_target_and_cancel_refuses_later_calls() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);
        zn_core::db::collections::create_collection(
            &db,
            "Browser target",
            None,
            None,
            zn_core::db::collections::CreateCollectionOptions {
                key: Some("BRCOLL01".into()),
            },
        )
        .unwrap();

        connector_request(
            &e,
            &req(
                "POST",
                "/connector/saveItems",
                Some(json!({ "sessionID": "BR-U1", "items": [article("Moved paper")] })),
            ),
        )
        .unwrap();
        let upd = connector_request(
            &e,
            &req(
                "POST",
                "/connector/updateSession",
                Some(json!({ "sessionID": "BR-U1", "target": "CBRCOLL01", "tags": ["t1"] })),
            ),
        )
        .unwrap();
        assert_eq!(upd.status, 200);
        assert_eq!(meta_get(&db, META_TARGET).as_deref(), Some("CBRCOLL01"));
        let moved = top_keys(&db, "Moved paper");
        let detail = zn_core::db::items::get_item_detail(&db, &moved[0])
            .unwrap()
            .unwrap();
        assert_eq!(detail.collections, vec!["BRCOLL01"]);

        // the next save goes where the popup last said
        let sel =
            connector_request(&e, &req("POST", "/connector/getSelectedCollection", None)).unwrap();
        let sel_body: Value = serde_json::from_slice(&sel.body).unwrap();
        assert_eq!(sel_body["id"], "CBRCOLL01", "{sel_body}");

        // cancel: what the session made goes to the Trash and its later calls get 409
        let cancel = connector_request(
            &e,
            &req("POST", "/connector/cancelSession?sessionID=BR-U1", None),
        )
        .unwrap();
        assert_eq!(cancel.status, 200);
        let body: Value = serde_json::from_slice(&cancel.body).unwrap();
        assert_eq!(body["cancelled"], true);
        assert!(top_keys(&db, "Moved paper").is_empty());
        let after = connector_request(
            &e,
            &req(
                "POST",
                "/connector/updateSession",
                Some(json!({ "sessionID": "BR-U1", "target": "L1" })),
            ),
        )
        .unwrap();
        assert_eq!(after.status, 409);

        // methods the browser library does not serve are not answered
        assert!(connector_request(&e, &req("POST", "/connector/getTranslators", None)).is_none());
        assert!(connector_request(&e, &req("POST", "/connector/revealInApp", None)).is_none());
    }

    #[test]
    fn export_zip_holds_the_database_with_relative_paths_and_every_attachment_folder() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);
        let (_parent, att) = insert_article_with_pdf(
            &db,
            "Exported paper",
            &format!("{STORAGE_ROOT}/ABCD1234/Paper.pdf"),
        );
        fs.put(
            &format!("{STORAGE_ROOT}/ABCD1234/Paper.pdf"),
            b"%PDF fake bytes",
        );
        fs.put(&format!("{STORAGE_ROOT}/ABCD1234/assets/pic.png"), b"png");
        let h = host(&db);

        let (zip, summary) = export_library_zip(&e, &h).unwrap();
        let entries = read_zip_with_limits(&zip, ZipLimits::default()).unwrap();
        let by_name: BTreeMap<&str, &Vec<u8>> =
            entries.iter().map(|f| (f.name.as_str(), &f.data)).collect();
        assert_eq!(
            by_name.keys().copied().collect::<Vec<_>>(),
            vec![
                "README.txt",
                "library.sqlite",
                "storage/ABCD1234/Paper.pdf",
                "storage/ABCD1234/assets/pic.png",
            ]
        );
        assert_eq!(
            by_name["storage/ABCD1234/Paper.pdf"].as_slice(),
            b"%PDF fake bytes"
        );

        // the copy of the database that was taken has the relative paths ...
        let image_paths: Vec<String> = serde_json::from_slice(by_name["library.sqlite"]).unwrap();
        assert_eq!(
            image_paths,
            vec!["attachments:storage/ABCD1234/Paper.pdf".to_owned()]
        );
        // ... and the live library kept its own
        assert_eq!(
            attachment_path(&db, &att),
            format!("{STORAGE_ROOT}/ABCD1234/Paper.pdf")
        );

        let s: Value = serde_json::from_str(&summary).unwrap();
        assert_eq!(s["items"], 2);
        assert_eq!(s["attachments"], 1);
        assert_eq!(s["files"], 2);
    }

    #[test]
    fn export_restores_lower_case_file_store_names_from_the_rows() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);
        insert_article_with_pdf(
            &db,
            "Old store",
            &format!("{STORAGE_ROOT}/ABCD1234/Paper.pdf"),
        );
        // a file store from before names kept their case
        fs.put(&format!("{STORAGE_ROOT}/abcd1234/paper.pdf"), b"x");
        let h = host(&db);
        let (zip, _) = export_library_zip(&e, &h).unwrap();
        let entries = read_zip_with_limits(&zip, ZipLimits::default()).unwrap();
        assert!(entries
            .iter()
            .any(|f| f.name == "storage/ABCD1234/Paper.pdf"));
    }

    #[test]
    fn import_of_a_zinc_folder_copies_rows_moves_files_and_clears_the_temporary_copy() {
        let _g = serial();
        // the library being imported (what the tab sent as <folder>/library.sqlite)
        let source = library();
        let (_p, att) = insert_article_with_pdf(
            &source,
            "Imported paper",
            "attachments:storage/IMPK0001/Imp.pdf",
        );
        source
            .execute(
                "UPDATE attachments SET link_mode = 'imported_file' WHERE item_key = ?",
                &[SqlValue::Text(att.clone())],
            )
            .unwrap();

        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);
        let h = host(&db);
        h.images
            .borrow_mut()
            .insert(format!("{IMPORT_ROOT}/zinc/library.sqlite"), source);

        // the tab sends the files one by one
        let mut put = req(
            "PUT",
            "/api/browser/import/file?path=zinc/library.sqlite",
            None,
        );
        put.body = Some(b"SQLite format 3\0".to_vec());
        assert_eq!(browser_api(&e, &h, &put).status, 200);
        let mut file = req(
            "PUT",
            "/api/browser/import/file?path=zinc/storage/IMPK0001/Imp.pdf",
            None,
        );
        file.body = Some(b"%PDF imported".to_vec());
        assert_eq!(browser_api(&e, &h, &file).status, 200);
        let mut extra = req(
            "PUT",
            "/api/browser/import/file?path=zinc/storage/IMPK0001/notes/n.txt",
            None,
        );
        extra.body = Some(b"sidecar".to_vec());
        assert_eq!(browser_api(&e, &h, &extra).status, 200);
        // a path that climbs out is refused
        let bad = req("PUT", "/api/browser/import/file?path=zinc/../x", None);
        assert_eq!(browser_api(&e, &h, &bad).status, 400);

        let run = browser_api(
            &e,
            &h,
            &req(
                "POST",
                "/api/browser/import/run",
                Some(json!({ "kind": "zinc" })),
            ),
        );
        assert_eq!(run.status, 200, "{}", String::from_utf8_lossy(&run.body));
        let r: Value = serde_json::from_slice(&run.body).unwrap();
        assert_eq!(r["kind"], "zinc");
        assert_eq!(r["items"], 2);
        assert_eq!(r["topLevelItems"], 1);
        assert_eq!(r["fileFolders"], 1);
        assert_eq!(r["missingFiles"], 0);

        assert_eq!(top_keys(&db, "Imported paper").len(), 1);
        assert_eq!(
            attachment_path(&db, &att),
            format!("{STORAGE_ROOT}/IMPK0001/Imp.pdf")
        );
        assert_eq!(
            fs.read_bytes(&format!("{STORAGE_ROOT}/IMPK0001/Imp.pdf"))
                .unwrap(),
            b"%PDF imported"
        );
        assert_eq!(
            fs.read_bytes(&format!("{STORAGE_ROOT}/IMPK0001/notes/n.txt"))
                .unwrap(),
            b"sidecar"
        );
        assert!(!fs.exists(IMPORT_ROOT), "the temporary copy is gone");

        let status = browser_api(&e, &h, &req("GET", "/api/browser/import/status", None));
        let st: Value = serde_json::from_slice(&status.body).unwrap();
        assert_eq!(st["phase"], "done");
        assert_eq!(st["result"]["items"], 2);

        // an import is for an empty library
        let again = browser_api(
            &e,
            &h,
            &req(
                "POST",
                "/api/browser/import/run",
                Some(json!({ "kind": "zinc" })),
            ),
        );
        assert_eq!(again.status, 409);
    }

    #[test]
    fn import_refuses_unknown_kinds_and_missing_files_and_cancel_clears_the_copy() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);
        let h = host(&db);

        let kind = browser_api(
            &e,
            &h,
            &req(
                "POST",
                "/api/browser/import/run",
                Some(json!({ "kind": "mendeley" })),
            ),
        );
        assert_eq!(kind.status, 400);
        let nothing = browser_api(
            &e,
            &h,
            &req(
                "POST",
                "/api/browser/import/run",
                Some(json!({ "kind": "zotero" })),
            ),
        );
        assert_eq!(nothing.status, 400);
        let msg: Value = serde_json::from_slice(&nothing.body).unwrap();
        assert_eq!(msg["error"], "zotero.sqlite was not sent");

        let mut put = req(
            "PUT",
            "/api/browser/import/file?path=zotero/zotero.sqlite",
            None,
        );
        put.body = Some(b"x".to_vec());
        assert_eq!(browser_api(&e, &h, &put).status, 200);
        assert!(fs.exists(IMPORT_ROOT));
        let del = browser_api(&e, &h, &req("DELETE", "/api/browser/import", None));
        assert_eq!(del.status, 200);
        assert!(!fs.exists(IMPORT_ROOT));
        assert_eq!(
            browser_api(&e, &h, &req("GET", "/api/browser/nothing", None)).status,
            404
        );
    }

    #[test]
    fn empty_removes_everything_after_confirmation_only() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);
        let h = host(&db);
        insert_article_with_pdf(
            &db,
            "To be emptied",
            &format!("{STORAGE_ROOT}/EMPT0001/a.pdf"),
        );
        fs.put(&format!("{STORAGE_ROOT}/EMPT0001/a.pdf"), b"pdf");
        assert!(count_of(&db, "SELECT count(*) AS n FROM items") > 0);

        // without {confirm: true} nothing happens
        let refused = browser_api(
            &e,
            &h,
            &req(
                "POST",
                "/api/browser/empty",
                Some(json!({ "confirm": "yes" })),
            ),
        );
        assert_eq!(refused.status, 400);
        assert!(count_of(&db, "SELECT count(*) AS n FROM items") > 0);
        assert!(fs.exists(STORAGE_ROOT));

        let done = browser_api(
            &e,
            &h,
            &req(
                "POST",
                "/api/browser/empty",
                Some(json!({ "confirm": true })),
            ),
        );
        assert_eq!(done.status, 200, "{}", String::from_utf8_lossy(&done.body));
        let r: Value = serde_json::from_slice(&done.body).unwrap();
        assert_eq!(r["ok"], true);
        assert_eq!(r["items"], 2);
        assert_eq!(r["files"], true);
        for sql in [
            "SELECT count(*) AS n FROM items",
            "SELECT count(*) AS n FROM attachments",
            "SELECT count(*) AS n FROM collections",
            "SELECT count(*) AS n FROM search",
        ] {
            assert_eq!(count_of(&db, sql), 0, "{sql}");
        }
        assert!(!fs.exists(STORAGE_ROOT), "attachment files are gone");
    }

    #[test]
    fn ping_and_the_library_free_methods_answer_without_a_session() {
        let _g = serial();
        let db = library();
        let fs = MemFs::default();
        let e = env(&db, &fs);

        let post = connector_request(&e, &req("POST", "/connector/ping", None)).unwrap();
        assert_eq!(post.status, 200);
        let body: Value = serde_json::from_slice(&post.body).unwrap();
        assert_eq!(body["prefs"]["supportsAttachmentUpload"], true);
        let get = connector_request(&e, &req("GET", "/connector/ping", None)).unwrap();
        assert_eq!(get.status, 200);
        assert!(String::from_utf8_lossy(&get.body).contains("Zotero is running"));
        for method in ["getClientHostnames", "proxies", "delaySync"] {
            let res =
                connector_request(&e, &req("POST", &format!("/connector/{method}"), None)).unwrap();
            assert!(res.status < 300, "{method}: {}", res.status);
        }
        // a session action without a session ID is refused, one for an unknown session is not found
        assert_eq!(
            connector_request(&e, &req("POST", "/connector/sessionItems", None))
                .unwrap()
                .status,
            400
        );
        assert_eq!(
            connector_request(
                &e,
                &req(
                    "POST",
                    "/connector/sessionItems?sessionID=NOPE-SESSION",
                    None
                )
            )
            .unwrap()
            .status,
            404
        );
    }
}
