//! Zotero 10 Local Web API v3 (`/api/users/:uid/*` and `/api/groups*`).
//!
//! Serves external Zotero integrations (Obsidian Zotero Integration / ZotLit, `pyzotero(local=True)`,
//! Raycast/Alfred, Pandoc/LaTeX scripts, third-party Zotero MCP servers) talking to Zinc's local
//! HTTP server on port 23119 using Zotero Web API v3 envelopes, headers, filtering, pagination,
//! export formats, and guarded write endpoints (items, collections, tags, synced settings).
//!
//! As in Zotero 10, reading is open and every write needs `Zotero-Server-ID` and a key that the
//! person gave the program (`connector_server/library_changes.rs`, `zn_engine_ctl::local_api_keys`).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::{json, Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::{header, is_extension_origin, json_response, no_content, read_json_body, text_response};
use zn_base::schema::{canonical_field, has_item_type};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_bbt::export_bibtex::{item_to_csl, BbtExportItem, BibOptions};
use zn_bbt::types::BbtExportFormat;
use zn_cite_format::CiteOutputFormat;
use zn_db::db::attachments::{get_attachment_with_base, insert_attachment_row, update_attachment_fields};
use zn_db::db::collections::{
    collection_exists, create_collection, delete_collection, list_collections, update_collection,
    Collection, CreateCollectionOptions, UpdateCollectionPatch,
};
use zn_db::db::items::{
    assert_item_shape, create_item, creator_name_match, patch_item_at, search_terms, set_items_deleted,
    CreateItemOptions, ItemDetail,
};
use zn_db::db::keys::{derive_columns, in_tx, is_valid_key, resolve_now_iso};
use zn_db::db::libraries::{
    assert_writable, get_library, library_by_group_id, library_of_collection, list_libraries,
    Library, LibraryType, USER_LIBRARY,
};
use zn_db::db::tags::{
    clear_tag_colors_in_tx, get_tag_colors_for, normalize_tag_colors, write_tag_colors_in_tx,
    TagColor,
};
use zn_db::files::storage::{
    configured_zotero_data_dir, effective_base_dir, guess_content_type, read_config,
};
use zn_search::search::fts::index_items;
use zn_search::searches::store::{get_saved_search, list_saved_searches};
use zn_search::searches::types::SavedSearch;
use zn_zport::bbt_rpc::export_better_format;

use super::RouteCtx;
use crate::connector_server::UiSelectionState;

const ZOTERO_API_VERSION: &str = "3";
/// Says only that this is the local API, and which one.
const ROOT_PATH: &str = "/api/";
const ZOTERO_CLIENT_VERSION: &str = "10.0.0";
const ZINC_CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_CLIENT_VERSION_LEN: usize = 64;
const MAX_WRITE_TOKEN_LEN: usize = 128;
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;
const MAX_QUICK_TERMS: usize = 16;
const MAX_WRITE_SETTINGS: usize = 50;
const MAX_DELETE_SETTINGS: usize = 50;
const MAX_SETTING_VALUE_CHARS: usize = 65_535;
const SETTINGS_SYNC_HEADER: &str = "X-Zinc-Settings-Sync";
const SETTINGS_SYNC_LOCAL_ONLY: &str = "local-only";
const LIKE_ESCAPE: &str = "ESCAPE '\\'";
const ANY_SKIP: &str = "('key', 'itemType', 'parentItem', 'dateAdded', 'dateModified', 'version', 'linkMode', 'contentType', 'md5', 'mtime')";

/// Dispatches Zotero Local Web API v3 requests (`/api/users/...` and `/api/groups...`).
///
/// Returns `None` for any path outside `/api/`, `/api/users/...` and `/api/groups` / `/api/groups/...`.
pub(crate) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest, enabled: bool) -> Option<ApiResponse> {
    if !matches_local_api_path(&req.path) {
        return None;
    }
    let server_id = match server_id(ctx.db, ctx.ui_selection) {
        Ok(id) => id,
        Err(err) => return Some(core_err_resp(&err, None)),
    };
    Some(with_server_id(answer(ctx, req, enabled, &server_id), &server_id))
}

fn answer(ctx: &RouteCtx<'_>, req: &ApiRequest, enabled: bool, server_id: &str) -> ApiResponse {
    if !enabled {
        let res = text_response(403, "text/plain; charset=utf-8", "Local API is not enabled");
        return with_zotero_headers(res, None, Some(0));
    }

    let method = req.method.to_ascii_uppercase();
    if let Some(rejection) = guard_request(req, &method) {
        return with_zotero_headers(rejection, None, Some(0));
    }

    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        let res = json_response(405, &json!({ "error": "Method not allowed" }));
        return with_zotero_headers(res, None, Some(0));
    }

    let effective_req = split_raw_query(req);
    if let Some(refused) = refuse_server_id(req, server_id)
        .or_else(|| refuse_api_version(effective_req.as_ref()))
    {
        return refused;
    }
    let mut res = if effective_req.path == ROOT_PATH {
        text_response(200, "text/plain", "Nothing to see here.")
    } else {
        dispatch(ctx, effective_req.as_ref(), &method)
    };
    if method == "HEAD" {
        res.body.clear();
    }
    res
}

/// Name of the server ID in the library's `meta` table. As in Zotero it belongs to the library,
/// so another library, or a new one, is another server for a program that remembers versions.
const SERVER_ID_META: &str = "zotero_local_api_server_id";
/// As in Zotero.
const SERVER_ID_CHARS: usize = 12;

pub(crate) fn saved_server_id(db: &dyn SqlBackend) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT value FROM meta WHERE name = ?",
        &[SqlValue::Text(SERVER_ID_META.to_owned())],
    )?;
    Ok(rows.first().and_then(|row| row.get_str("value")).map(str::to_owned))
}

/// The ID of this library for `Zotero-Server-ID`, made the first time it is needed.
pub(crate) fn server_id(db: &dyn SqlBackend, ui: &UiSelectionState) -> CoreResult<String> {
    if let Some(id) = saved_server_id(db)? {
        return Ok(id);
    }
    let mut id = zn_engine_ctl::local_auth::generate_token()
        .map_err(|err| CoreError::http(500, err.to_string()))?;
    id.truncate(SERVER_ID_CHARS);
    // Not a change of the library that the window has to know about.
    let _self_write = ui.begin_self_write();
    // The servers of the other ports may do the same at this moment. The first one counts.
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?) ON CONFLICT(name) DO NOTHING",
        &[SqlValue::Text(SERVER_ID_META.to_owned()), SqlValue::Text(id.clone())],
    )?;
    Ok(saved_server_id(db)?.unwrap_or(id))
}

/// The headers of every answer of Zotero's local API.
pub(crate) fn with_server_id(mut res: ApiResponse, server_id: &str) -> ApiResponse {
    if !res.headers.contains_key("Zotero-API-Version") {
        res = with_zotero_headers(res, None, None);
    }
    res.headers.insert("Zotero-Server-ID".to_owned(), server_id.to_owned());
    res
}

/// A program that names a server must mean this one, and one that writes must name it.
pub(crate) fn refuse_server_id(req: &ApiRequest, server_id: &str) -> Option<ApiResponse> {
    let refuse = |status, message: &str| Some(text_response(status, "text/plain", message));
    match header(req, "zotero-server-id").filter(|id| !id.is_empty()) {
        Some(id) if id == server_id => None,
        Some(_) => refuse(412, "Zotero-Server-ID does not match this server"),
        None if is_write_method(&req.method) => refuse(428, "Zotero-Server-ID not provided"),
        None => None,
    }
}

fn is_write_method(method: &str) -> bool {
    ["POST", "PUT", "PATCH", "DELETE"]
        .iter()
        .any(|write| method.eq_ignore_ascii_case(write))
}

/// `None` when the request has a key that allows a change, which uses up a key for one change.
/// The key can come in the places where Zotero looks for it, in the same order.
fn refuse_key(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let bearer = || {
        let (scheme, key) = header(req, "authorization")?.trim().split_once(char::is_whitespace)?;
        scheme.eq_ignore_ascii_case("bearer").then(|| key.trim())
    };
    let key = header(req, "zotero-api-key")
        .filter(|key| !key.is_empty())
        .or_else(|| req.query.get("key").map(String::as_str).filter(|key| !key.is_empty()))
        .or_else(bearer)
        .filter(|key| !key.is_empty());
    let Some(key) = key else {
        let mut res = text_response(
            401,
            "text/plain",
            "API key required -- POST /api/local/authorize to obtain one",
        );
        res.headers.insert(
            "WWW-Authenticate".to_owned(),
            "Zotero-API-Key realm=\"Zotero Local API\"".to_owned(),
        );
        return Some(res);
    };
    (!ctx.ui_selection.local_api_keys().accept(key))
        .then(|| text_response(401, "text/plain", "Invalid or expired API key"))
}

/// Only `/api/` answers whatever version was asked for, so a program can find out this one.
fn refuse_api_version(req: &ApiRequest) -> Option<ApiResponse> {
    let asked = header(req, "zotero-api-version")
        .or_else(|| req.query.get("v").map(String::as_str))
        .map(str::trim)
        .filter(|version| !version.is_empty() && *version != ZOTERO_API_VERSION)?;
    (req.path != ROOT_PATH).then(|| {
        text_response(501, "text/plain", format!("API version not implemented: {asked}"))
    })
}

fn matches_local_api_path(raw_path: &str) -> bool {
    let path = raw_path.split_once('?').map_or(raw_path, |(p, _)| p);
    path == ROOT_PATH
        || path.starts_with("/api/users/")
        || path == "/api/groups"
        || path.starts_with("/api/groups/")
}

fn split_raw_query(req: &ApiRequest) -> Cow<'_, ApiRequest> {
    let Some((path, raw_query)) = req.path.split_once('?') else {
        return Cow::Borrowed(req);
    };
    let mut query = req.query.clone();
    for (k, v) in parse_query_string(raw_query) {
        query.insert(k, v);
    }
    Cow::Owned(ApiRequest {
        method: req.method.clone(),
        path: path.to_owned(),
        query,
        headers: req.headers.clone(),
        body: req.body.clone(),
    })
}

/// Rejects cross-origin browser CSRF attempts and non-loopback `Host` headers.
fn guard_request(req: &ApiRequest, method: &str) -> Option<ApiResponse> {
    if let Some(host) = header(req, "host")
        && !is_loopback_host(host)
    {
        return Some(json_response(403, &json!({ "error": "Forbidden host" })));
    }

    let is_write = !matches!(method, "GET" | "HEAD" | "OPTIONS");
    if is_write
        && let Some(origin) = header(req, "origin")
    {
        let origin_trimmed = origin.trim();
        let same_origin = header(req, "host").is_some_and(|host| {
            let h = host.trim();
            format!("http://{h}").eq_ignore_ascii_case(origin_trimmed)
                || format!("https://{h}").eq_ignore_ascii_case(origin_trimmed)
        });
        if !same_origin
            && !is_loopback_origin(origin_trimmed)
            && !is_extension_origin(Some(origin_trimmed))
        {
            return Some(json_response(
                403,
                &json!({ "error": "Forbidden cross-origin request" }),
            ));
        }
    }

    None
}

fn is_loopback_origin(origin: &str) -> bool {
    let rest = if let Some(r) = origin.strip_prefix("http://") {
        r
    } else if let Some(r) = origin.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return false;
    }
    is_loopback_host(rest)
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        let Some((addr, suffix)) = rest.split_once(']') else {
            return false;
        };
        let port = if suffix.is_empty() {
            None
        } else if let Some(p) = suffix.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        (addr, port)
    } else if let Some((name, port)) = host.split_once(':') {
        if port.contains(':') {
            return false;
        }
        (name, Some(port))
    } else {
        (host.as_str(), None)
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1")
        && port.is_none_or(|p| !p.is_empty() && p.parse::<u16>().is_ok())
}

#[derive(Debug, Clone)]
struct LibraryScope {
    library_id: i64,
    lib_type: LibraryType,
    /// External API identifier: `0` (or requested `:uid`) for user, `group_id` for groups.
    api_id: i64,
    name: String,
    api_prefix: String,
    select_prefix: String,
    web_prefix: String,
}

impl LibraryScope {
    fn user(uid_str: &str, uid: i64, name: String) -> Self {
        Self {
            library_id: USER_LIBRARY,
            lib_type: LibraryType::User,
            api_id: uid,
            name,
            api_prefix: format!("/api/users/{uid_str}"),
            select_prefix: "zotero://select/library".to_owned(),
            web_prefix: format!("https://www.zotero.org/users/{uid_str}"),
        }
    }

    fn group(lib: &Library) -> Self {
        let gid = lib.group_id.unwrap_or(lib.id);
        Self {
            library_id: lib.id,
            lib_type: LibraryType::Group,
            api_id: gid,
            name: lib.name.clone(),
            api_prefix: format!("/api/groups/{gid}"),
            select_prefix: format!("zotero://select/groups/{gid}"),
            web_prefix: format!("https://www.zotero.org/groups/{gid}"),
        }
    }

    fn library_json(&self) -> Value {
        json!({
            "type": self.lib_type.as_str(),
            "id": self.api_id,
            "name": self.name,
            "links": {
                "alternate": {
                    "href": self.web_prefix,
                    "type": "text/html"
                }
            }
        })
    }
}

fn dispatch(ctx: &RouteCtx<'_>, req: &ApiRequest, method: &str) -> ApiResponse {
    let trimmed = req.path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    let is_read = matches!(method, "GET" | "HEAD");

    match parts.as_slice() {
        ["api", "groups"] => {
            if !is_read {
                return err_resp(405, "Method not allowed", None, Some(0));
            }
            handle_groups_list(ctx, req)
        }
        ["api", "groups", gid_raw, rest @ ..] => {
            let gid_str = decode_segment(gid_raw);
            let Ok(gid) = gid_str.parse::<i64>() else {
                return err_resp(404, "Group not found", None, Some(0));
            };
            let lib = match resolve_group_library(ctx.db, gid) {
                Ok(Some(l)) => l,
                Ok(None) => return err_resp(404, "Group not found", None, Some(0)),
                Err(e) => return core_err_resp(&e, Some(0)),
            };
            let scope = LibraryScope::group(&lib);
            dispatch_scope(ctx, req, &scope, method, rest)
        }
        ["api", "users", uid_raw, "groups"] => {
            let uid_str = decode_segment(uid_raw);
            if !is_digits(&uid_str) {
                return err_resp(404, "User not found", None, Some(0));
            }
            if !is_read {
                return err_resp(405, "Method not allowed", None, Some(0));
            }
            handle_groups_list(ctx, req)
        }
        ["api", "users", uid_raw, rest @ ..] => {
            let uid_str = decode_segment(uid_raw);
            if !is_digits(&uid_str) {
                return err_resp(404, "User not found", None, Some(0));
            }
            let uid = uid_str.parse::<i64>().unwrap_or(0);
            let name = get_library(ctx.db, USER_LIBRARY)
                .ok()
                .flatten()
                .map(|l| l.name)
                .unwrap_or_else(|| "My Library".to_owned());
            let scope = LibraryScope::user(&uid_str, uid, name);
            dispatch_scope(ctx, req, &scope, method, rest)
        }
        _ => err_resp(404, "Not found", None, Some(0)),
    }
}

fn dispatch_scope(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    method: &str,
    rest: &[&str],
) -> ApiResponse {
    let last_mod = library_max_version(ctx.db, scope.library_id).unwrap_or(0);
    let tracked_cv = load_client_version(ctx.db, scope.library_id);

    if !matches!(method, "GET" | "HEAD") {
        return dispatch_write_scope(ctx, req, scope, method, rest, last_mod, tracked_cv.as_deref());
    }

    let result: CoreResult<(ApiResponse, Option<usize>)> = match rest {
        ["items"] => handle_items_list(ctx, req, scope, ItemListKind::All),
        ["items", "top"] => handle_items_list(ctx, req, scope, ItemListKind::Top),
        ["items", "trash"] => handle_items_list(ctx, req, scope, ItemListKind::Trash),
        ["items", "tags"] => handle_tags_list(ctx, req, scope, None),
        ["items", key] => handle_item_single(ctx, req, scope, &decode_segment(key)),
        ["items", key, "children"] => {
            let k = decode_segment(key);
            handle_items_list(ctx, req, scope, ItemListKind::Children(k))
        }
        ["items", key, "tags"] => handle_item_tags(ctx, req, scope, &decode_segment(key)),
        ["items", key, "file"] => handle_item_file(ctx, req, scope, &decode_segment(key)),
        ["items", key, "fulltext"] => handle_item_fulltext(ctx, scope, &decode_segment(key)),
        ["collections"] => handle_collections_list(ctx, req, scope, CollectionListKind::All),
        ["collections", "top"] => handle_collections_list(ctx, req, scope, CollectionListKind::Top),
        ["collections", key] => handle_collection_single(ctx, req, scope, &decode_segment(key)),
        ["collections", key, "collections"] => {
            let k = decode_segment(key);
            handle_collections_list(ctx, req, scope, CollectionListKind::Children(k))
        }
        ["collections", key, "items"] => {
            let k = decode_segment(key);
            handle_items_list(ctx, req, scope, ItemListKind::Collection { key: k, top: false })
        }
        ["collections", key, "items", "top"] => {
            let k = decode_segment(key);
            handle_items_list(ctx, req, scope, ItemListKind::Collection { key: k, top: true })
        }
        ["collections", key, "tags"] => {
            let k = decode_segment(key);
            handle_tags_list(ctx, req, scope, Some(&k))
        }
        ["tags"] => handle_tags_list(ctx, req, scope, None),
        ["searches"] => handle_searches_list(ctx, req, scope),
        ["searches", key] => handle_search_single(ctx, req, scope, &decode_segment(key)),
        ["deleted"] => handle_deleted(ctx, req, scope),
        ["settings"] => handle_settings_list(ctx, req, scope),
        ["settings", key] => handle_setting_single(ctx, req, scope, &decode_segment(key)),
        ["publications", "items"] => handle_publications_items(req),
        _ => Err(CoreError::http(404, "Not found")),
    };

    match result {
        Ok((res, total)) => {
            with_zotero_headers_cv(res, total, Some(last_mod), tracked_cv.as_deref())
        }
        Err(e) => core_err_resp_cv(&e, Some(last_mod), tracked_cv.as_deref()),
    }
}

fn dispatch_write_scope(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    method: &str,
    rest: &[&str],
    last_mod: i64,
    tracked_cv: Option<&str>,
) -> ApiResponse {
    if let Some(refused) = refuse_key(ctx, req) {
        return refused;
    }
    if let Err(e) = assert_writable(ctx.db, scope.library_id) {
        return core_err_resp_cv(&e, Some(last_mod), tracked_cv);
    }

    let write_token = extract_write_token(req);
    if let Some(ref token) = write_token
        && let Some(cached) = lookup_write_token(ctx.db, scope.library_id, token, tracked_cv)
    {
        return cached;
    }

    let outcome: CoreResult<(ApiResponse, i64, Option<String>)> = match (method, rest) {
        ("POST", ["items"]) => handle_post_items(ctx, req, scope, last_mod),
        ("DELETE", ["items"]) => handle_delete_items_batch(ctx, req, scope, last_mod),
        ("PUT", ["items", key]) => {
            handle_put_or_patch_item(ctx, req, scope, &decode_segment(key), true)
        }
        ("PATCH", ["items", key]) => {
            handle_put_or_patch_item(ctx, req, scope, &decode_segment(key), false)
        }
        ("DELETE", ["items", key]) => {
            handle_delete_item_single(ctx, req, scope, &decode_segment(key))
        }
        ("POST", ["collections"]) => handle_post_collections(ctx, req, scope, last_mod),
        ("DELETE", ["collections"]) => handle_delete_collections_batch(ctx, req, scope, last_mod),
        ("PUT", ["collections", key]) => {
            handle_put_or_patch_collection(ctx, req, scope, &decode_segment(key), true)
        }
        ("PATCH", ["collections", key]) => {
            handle_put_or_patch_collection(ctx, req, scope, &decode_segment(key), false)
        }
        ("DELETE", ["collections", key]) => {
            handle_delete_collection_single(ctx, req, scope, &decode_segment(key))
        }
        ("DELETE", ["tags"]) => handle_delete_tags(ctx, req, scope, last_mod),
        ("POST", ["settings"]) => handle_post_settings(ctx, req, scope, last_mod),
        ("DELETE", ["settings"]) => handle_delete_settings_batch(ctx, req, scope, last_mod),
        ("PUT", ["settings", key]) => {
            handle_put_setting(ctx, req, scope, &decode_segment(key))
        }
        ("DELETE", ["settings", key]) => {
            handle_delete_setting(ctx, req, scope, &decode_segment(key))
        }
        (
            _,
            ["items"]
            | ["items", "top" | "trash" | "tags"]
            | ["items", _]
            | ["items", _, "children" | "tags" | "file" | "fulltext"]
            | ["collections"]
            | ["collections", "top"]
            | ["collections", _]
            | ["collections", _, "collections" | "items" | "tags"]
            | ["collections", _, "items", "top"]
            | ["tags"]
            | ["searches"]
            | ["searches", _]
            | ["deleted"]
            | ["settings"]
            | ["settings", _]
            | ["publications", "items"],
        ) => Err(CoreError::http(405, "Method not allowed")),
        _ => Err(CoreError::http(404, "Not found")),
    };

    match outcome {
        Ok((mut res, new_ver, new_cv)) => {
            let eff_cv = new_cv.as_deref().or(tracked_cv);
            if let Some(ref cv) = new_cv {
                let _ = persist_client_version(ctx.db, scope.library_id, cv);
            }
            if let Some(ref token) = write_token {
                res.headers
                    .insert("Zotero-Write-Token".to_owned(), token.clone());
                let _ = store_write_token(ctx.db, scope.library_id, token, &res, new_ver, eff_cv);
            }
            with_zotero_headers_cv(res, None, Some(new_ver), eff_cv)
        }
        Err(e) => core_err_resp_cv(&e, Some(last_mod), tracked_cv),
    }
}

// -----------------------------------------------------------------------------
// Groups
// -----------------------------------------------------------------------------

fn resolve_group_library(db: &dyn SqlBackend, gid: i64) -> CoreResult<Option<Library>> {
    if let Some(lib) = library_by_group_id(db, gid)? {
        if lib.library_type == LibraryType::Group && !lib.removed {
            return Ok(Some(lib));
        }
        return Ok(None);
    }
    if let Some(lib) = get_library(db, gid)? {
        if lib.library_type == LibraryType::Group && !lib.removed {
            return Ok(Some(lib));
        }
    }
    Ok(None)
}

fn handle_groups_list(ctx: &RouteCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let libs = match list_libraries(ctx.db, false) {
        Ok(l) => l,
        Err(e) => return core_err_resp(&e, Some(0)),
    };
    let groups: Vec<Library> = libs
        .into_iter()
        .filter(|l| l.library_type == LibraryType::Group)
        .collect();

    let (start, limit) = match parse_pagination(req) {
        Ok(p) => p,
        Err(e) => return core_err_resp(&e, Some(0)),
    };
    let total = groups.len();
    let base_url = request_base_url(req);

    let meta_rows = ctx
        .db
        .query_rows(
            "SELECT id, group_version, added_at FROM libraries WHERE type = 'group' AND removed = 0",
            &[],
        )
        .unwrap_or_default();
    let mut lib_meta: HashMap<i64, (i64, String)> = HashMap::new();
    let mut max_ver = 0i64;
    for r in meta_rows {
        if let Some(id) = r.get_i64("id") {
            let ver = r.get_i64("group_version").unwrap_or(0);
            if ver > max_ver {
                max_ver = ver;
            }
            let added = r
                .get_str("added_at")
                .unwrap_or("1970-01-01T00:00:00Z")
                .to_owned();
            lib_meta.insert(id, (ver, added));
        }
    }

    let count_rows = ctx
        .db
        .query_rows(
            "SELECT library_id, COUNT(*) AS n FROM items
             WHERE deleted = 0 AND parent_key IS NULL AND item_type <> 'annotation'
             GROUP BY library_id",
            &[],
        )
        .unwrap_or_default();
    let mut counts: HashMap<i64, i64> = HashMap::new();
    for r in count_rows {
        if let Some(lid) = r.get_i64("library_id") {
            counts.insert(lid, r.get_i64("n").unwrap_or(0));
        }
    }

    let page: Vec<Value> = groups
        .into_iter()
        .skip(start)
        .take(limit)
        .map(|g| {
            let gid = g.group_id.unwrap_or(g.id);
            let (ver, added) = lib_meta
                .get(&g.id)
                .cloned()
                .unwrap_or_else(|| (0, "1970-01-01T00:00:00Z".to_owned()));
            let num_items = counts.get(&g.id).copied().unwrap_or(0);
            let lib_edit = if g.editable { "members" } else { "admins" };
            let file_edit = if g.files_editable { "members" } else { "none" };
            json!({
                "id": gid,
                "version": ver,
                "links": {
                    "self": {
                        "href": format!("{base_url}/api/groups/{gid}"),
                        "type": "application/json"
                    },
                    "alternate": {
                        "href": format!("https://www.zotero.org/groups/{gid}"),
                        "type": "text/html"
                    }
                },
                "meta": {
                    "created": added,
                    "lastModified": added,
                    "numItems": num_items
                },
                "data": {
                    "id": gid,
                    "version": ver,
                    "name": g.name,
                    "owner": 0,
                    "type": "Private",
                    "description": "",
                    "url": "",
                    "libraryEditing": lib_edit,
                    "libraryReading": "members",
                    "fileEditing": file_edit
                }
            })
        })
        .collect();

    with_zotero_headers(json_response(200, &page), Some(total), Some(max_ver))
}

// -----------------------------------------------------------------------------
// Items
// -----------------------------------------------------------------------------

enum ItemListKind {
    All,
    Top,
    Trash,
    Children(String),
    Collection { key: String, top: bool },
}

struct ItemRow {
    key: String,
    item_type: String,
    parent_key: Option<String>,
    title: String,
    creators_summary: String,
    year: Option<i64>,
    version: i64,
    data: Map<String, Value>,
}

fn handle_items_list(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    kind: ItemListKind,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    let db = ctx.db;

    let mut where_parts: Vec<String> = vec!["i.library_id = ?".to_owned(), "i.item_type <> 'annotation'".to_owned()];
    let mut params: Vec<SqlValue> = vec![SqlValue::Integer(scope.library_id)];

    match &kind {
        ItemListKind::All => {
            where_parts.push("i.deleted = 0".to_owned());
        }
        ItemListKind::Top => {
            where_parts.push("i.deleted = 0".to_owned());
            where_parts.push("i.parent_key IS NULL".to_owned());
        }
        ItemListKind::Trash => {
            where_parts.push("i.deleted = 1".to_owned());
        }
        ItemListKind::Children(parent_key) => {
            require_item_in_library(db, parent_key, scope.library_id)?;
            where_parts.push("i.deleted = 0".to_owned());
            where_parts.push("i.parent_key = ?".to_owned());
            params.push(SqlValue::Text(parent_key.clone()));
        }
        ItemListKind::Collection { key, top } => {
            require_collection_in_library(db, key, scope.library_id)?;
            where_parts.push("i.deleted = 0".to_owned());
            where_parts.push(
                "EXISTS (SELECT 1 FROM collection_items ci WHERE ci.collection_key = ? AND ci.item_key = i.key)".to_owned(),
            );
            params.push(SqlValue::Text(key.clone()));
            if *top {
                where_parts.push("i.parent_key IS NULL".to_owned());
            }
        }
    }

    if let Some(item_keys_raw) = req.query.get("itemKey").filter(|s| !s.trim().is_empty()) {
        let keys: Vec<&str> = item_keys_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if keys.is_empty() {
            where_parts.push("0".to_owned());
        } else {
            let keys_json = serde_json::to_string(&keys)?;
            where_parts.push("i.key IN (SELECT value FROM json_each(?))".to_owned());
            params.push(SqlValue::Text(keys_json));
        }
    }

    if let Some(item_type_raw) = req.query.get("itemType").filter(|s| !s.trim().is_empty()) {
        apply_item_type_filter(item_type_raw, &mut where_parts, &mut params)?;
    }

    if let Some(tag_raw) = req.query.get("tag").filter(|s| !s.trim().is_empty()) {
        apply_tag_filter(tag_raw, &mut where_parts, &mut params);
    }

    if let Some(q_raw) = req.query.get("q").filter(|s| !s.trim().is_empty()) {
        let qmode = req
            .query
            .get("qmode")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("titleCreatorYear");
        let quick_all = zn_db::migrations::has_quick_all(db)?;
        apply_search_filter(q_raw, qmode, quick_all, &mut where_parts, &mut params)?;
    }

    let order_by = resolve_item_sort(req)?;
    let (start, limit) = parse_pagination(req)?;
    let where_sql = where_parts.join(" AND ");

    let count_sql = format!("SELECT COUNT(*) AS n FROM items i WHERE {where_sql}");
    let count_rows = db.query_rows(&count_sql, &params)?;
    let total = count_rows
        .first()
        .and_then(|r| r.get_i64("n"))
        .unwrap_or(0)
        .max(0) as usize;

    let mut page_params = params;
    page_params.push(SqlValue::Integer(limit as i64));
    page_params.push(SqlValue::Integer(start as i64));

    let data_sql = format!(
        "SELECT i.key, i.item_type, i.parent_key, i.title, i.creators_summary, i.year,
                i.data, i.date_added, i.date_modified, i.version, i.deleted
         FROM items i
         WHERE {where_sql}
         ORDER BY {order_by}
         LIMIT ? OFFSET ?"
    );
    let rows = db.query_rows(&data_sql, &page_params)?;
    let items: Vec<ItemRow> = rows.iter().map(parse_item_row).collect();

    let resp = format_items_response(ctx, req, scope, items)?;
    Ok((resp, Some(total)))
}

fn handle_item_single(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Item not found"));
    }
    let rows = ctx.db.query_rows(
        "SELECT key, item_type, parent_key, title, creators_summary, year,
                data, date_added, date_modified, version, deleted
         FROM items
         WHERE key = ? AND library_id = ? AND item_type <> 'annotation'",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(scope.library_id),
        ],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "Item not found"));
    };
    let item = parse_item_row(row);
    let resp = format_single_item_response(ctx, req, scope, item)?;
    Ok((resp, None))
}

fn handle_item_tags(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    require_item_in_library(ctx.db, key, scope.library_id)?;
    let rows = ctx.db.query_rows(
        "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag COLLATE NOCASE",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let (start, limit) = parse_pagination(req)?;
    let total = rows.len();
    let base_url = request_base_url(req);
    let page: Vec<Value> = rows
        .into_iter()
        .skip(start)
        .take(limit)
        .filter_map(|r| {
            let tag = r.get_str("tag")?.to_owned();
            let ty = r.get_i64("type").unwrap_or(0);
            Some(tag_envelope(&base_url, scope, &tag, ty, 1))
        })
        .collect();
    Ok((json_response(200, &page), Some(total)))
}

fn handle_item_file(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    let rows = ctx.db.query_rows(
        "SELECT item_type FROM items WHERE key = ? AND library_id = ? AND deleted = 0",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(scope.library_id),
        ],
    )?;
    let Some(item_row) = rows.first() else {
        return Err(CoreError::http(404, "Attachment not found"));
    };
    if item_row.get_str("item_type") != Some("attachment") {
        return Err(CoreError::http(404, "Item is not an attachment"));
    }

    let base_dir = effective_attachment_base_dir(ctx.db_path);
    let att = get_attachment_with_base(ctx.db, key, base_dir.as_deref())?
        .ok_or_else(|| CoreError::http(404, "Attachment file not found"))?;
    let path = att
        .path
        .filter(|p| !p.is_empty())
        .ok_or_else(|| CoreError::http(404, "Attachment file not found on disk"))?;

    let meta = std::fs::metadata(&path)
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| CoreError::http(404, "Attachment file not found on disk"))?;
    let size = meta.len();

    let content_type = att
        .content_type
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| guess_content_type(&path));

    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), content_type);
    headers.insert("accept-ranges".to_owned(), "bytes".to_owned());
    headers.insert("cache-control".to_owned(), "no-cache".to_owned());

    let is_head = req.method.eq_ignore_ascii_case("HEAD");
    if let Some(range) = header(req, "range")
        && let Some((start, end, unsatisfiable)) = parse_byte_range(range, size)
    {
        if unsatisfiable {
            headers.insert("content-range".to_owned(), format!("bytes */{size}"));
            return Ok((
                ApiResponse {
                    status: 416,
                    headers,
                    body: Vec::new(),
                },
                None,
            ));
        }
        let len = (end - start + 1) as usize;
        headers.insert(
            "content-range".to_owned(),
            format!("bytes {start}-{end}/{size}"),
        );
        headers.insert("content-length".to_owned(), len.to_string());
        let body = if is_head {
            Vec::new()
        } else {
            read_file_range(&path, start, len)?
        };
        return Ok((
            ApiResponse {
                status: 206,
                headers,
                body,
            },
            None,
        ));
    }

    headers.insert("content-length".to_owned(), size.to_string());
    let body = if is_head || size == 0 {
        Vec::new()
    } else {
        read_file_range(&path, 0, size as usize)?
    };
    Ok((
        ApiResponse {
            status: 200,
            headers,
            body,
        },
        None,
    ))
}

fn handle_item_fulltext(
    ctx: &RouteCtx<'_>,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    require_item_in_library(ctx.db, key, scope.library_id)?;
    let rows = ctx.db.query_rows(
        "SELECT content FROM fulltext WHERE attachment_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(content) = rows.first().and_then(|r| r.get_str("content")) else {
        return Err(CoreError::http(404, "Full-text content not found"));
    };
    let chars = content.chars().count();
    Ok((
        json_response(
            200,
            &json!({
                "content": content,
                "indexedPages": 0,
                "totalPages": 0,
                "indexedChars": chars,
                "totalChars": chars
            }),
        ),
        None,
    ))
}

fn handle_publications_items(req: &ApiRequest) -> CoreResult<(ApiResponse, Option<usize>)> {
    let format = requested_format(req);
    let res = match format.as_str() {
        "json" => json_response(200, &Vec::<Value>::new()),
        "keys" => text_response(200, "text/plain; charset=utf-8", ""),
        "versions" => json_response(200, &Map::<String, Value>::new()),
        "csljson" => json_response(200, &json!({ "items": [] })),
        "bibtex" | "biblatex" => text_response(200, "application/x-bibtex; charset=utf-8", ""),
        other => return Err(CoreError::http(400, format!("Unsupported format: {other}"))),
    };
    Ok((res, Some(0)))
}

// -----------------------------------------------------------------------------
// Collections
// -----------------------------------------------------------------------------

enum CollectionListKind {
    All,
    Top,
    Children(String),
}

fn handle_collections_list(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    kind: CollectionListKind,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    if let CollectionListKind::Children(ref parent_key) = kind {
        require_collection_in_library(ctx.db, parent_key, scope.library_id)?;
    }

    let all = list_collections(ctx.db, scope.library_id)?;
    let mut sub_counts: HashMap<String, i64> = HashMap::new();
    let mut versions: HashMap<String, i64> = HashMap::new();
    for c in &all {
        if let Some(ref pk) = c.parent_key
            && !pk.is_empty()
        {
            *sub_counts.entry(pk.clone()).or_insert(0) += 1;
        }
    }
    for r in ctx.db.query_rows(
        "SELECT key, version FROM collections WHERE library_id = ?",
        &[SqlValue::Integer(scope.library_id)],
    )? {
        if let Some(k) = r.get_str("key") {
            versions.insert(k.to_owned(), r.get_i64("version").unwrap_or(0));
        }
    }

    let mut filtered: Vec<Collection> = all
        .into_iter()
        .filter(|c| match &kind {
            CollectionListKind::All => true,
            CollectionListKind::Top => c.parent_key.as_deref().is_none_or(str::is_empty),
            CollectionListKind::Children(pk) => c.parent_key.as_deref() == Some(pk.as_str()),
        })
        .collect();

    if let Some(q_raw) = req.query.get("q").filter(|s| !s.trim().is_empty()) {
        let needle = q_raw.trim().to_ascii_lowercase();
        filtered.retain(|c| c.name.to_ascii_lowercase().contains(&needle));
    }

    sort_collections(req, &mut filtered)?;

    let (start, limit) = parse_pagination(req)?;
    let total = filtered.len();
    let page: Vec<Collection> = filtered.into_iter().skip(start).take(limit).collect();

    let format = requested_format(req);
    let base_url = request_base_url(req);
    let res = match format.as_str() {
        "json" => {
            let arr: Vec<Value> = page
                .iter()
                .map(|c| {
                    let ver = versions.get(&c.key).copied().unwrap_or(0);
                    let num_colls = sub_counts.get(&c.key).copied().unwrap_or(0);
                    collection_envelope(&base_url, scope, c, ver, num_colls)
                })
                .collect();
            json_response(200, &arr)
        }
        "keys" => {
            let keys: Vec<&str> = page.iter().map(|c| c.key.as_str()).collect();
            text_response(200, "text/plain; charset=utf-8", keys.join("\n"))
        }
        "versions" => {
            let mut map = Map::new();
            for c in &page {
                let ver = versions.get(&c.key).copied().unwrap_or(0);
                map.insert(c.key.clone(), Value::from(ver));
            }
            json_response(200, &Value::Object(map))
        }
        other => return Err(CoreError::http(400, format!("Unsupported format: {other}"))),
    };
    Ok((res, Some(total)))
}

fn handle_collection_single(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Collection not found"));
    }
    let all = list_collections(ctx.db, scope.library_id)?;
    let mut num_colls = 0i64;
    let mut found: Option<Collection> = None;
    for c in all {
        if c.parent_key.as_deref() == Some(key) {
            num_colls += 1;
        }
        if c.key == key {
            found = Some(c);
        }
    }
    let Some(coll) = found else {
        return Err(CoreError::http(404, "Collection not found"));
    };
    let ver = ctx
        .db
        .query_rows(
            "SELECT version FROM collections WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?
        .first()
        .and_then(|r| r.get_i64("version"))
        .unwrap_or(0);
    let base_url = request_base_url(req);
    let env = collection_envelope(&base_url, scope, &coll, ver, num_colls);
    Ok((json_response(200, &env), None))
}

fn collection_envelope(
    base_url: &str,
    scope: &LibraryScope,
    c: &Collection,
    version: i64,
    num_collections: i64,
) -> Value {
    let parent_val = match c.parent_key.as_deref().filter(|s| !s.is_empty()) {
        Some(pk) => Value::String(pk.to_owned()),
        None => Value::Bool(false),
    };
    json!({
        "key": c.key,
        "version": version,
        "library": scope.library_json(),
        "links": {
            "self": {
                "href": format!("{base_url}{}/collections/{}", scope.api_prefix, c.key),
                "type": "application/json"
            },
            "alternate": {
                "href": format!("{}/collections/{}", scope.select_prefix, c.key),
                "type": "text/html"
            }
        },
        "meta": {
            "numCollections": num_collections,
            "numItems": c.item_count
        },
        "data": {
            "key": c.key,
            "version": version,
            "name": c.name,
            "parentCollection": parent_val,
            "relations": {}
        }
    })
}

// -----------------------------------------------------------------------------
// Tags
// -----------------------------------------------------------------------------

fn handle_tags_list(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    collection_key: Option<&str>,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    let mut where_parts = vec!["i.deleted = 0".to_owned(), "i.library_id = ?".to_owned()];
    let mut params = vec![SqlValue::Integer(scope.library_id)];

    if let Some(ck) = collection_key {
        require_collection_in_library(ctx.db, ck, scope.library_id)?;
        where_parts.push(
            "EXISTS (SELECT 1 FROM collection_items ci WHERE ci.collection_key = ? AND ci.item_key = i.key)".to_owned(),
        );
        params.push(SqlValue::Text(ck.to_owned()));
    }

    if let Some(q_raw) = req.query.get("q").filter(|s| !s.trim().is_empty()) {
        where_parts.push(format!("t.tag LIKE ? {LIKE_ESCAPE}"));
        params.push(SqlValue::Text(format!("%{}%", like_escape(q_raw.trim()))));
    }

    let order_by = match req.query.get("sort").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some("numItems") => {
            let dir = parse_direction(req, "desc")?;
            format!("num_items {dir}, t.tag COLLATE NOCASE ASC")
        }
        _ => {
            let dir = parse_direction(req, "asc")?;
            format!("t.tag COLLATE NOCASE {dir}")
        }
    };

    let where_sql = where_parts.join(" AND ");
    let rows = ctx.db.query_rows(
        &format!(
            "SELECT t.tag, MIN(t.type) AS tag_type, COUNT(DISTINCT t.item_key) AS num_items
             FROM item_tags t
             JOIN items i ON i.key = t.item_key
             WHERE {where_sql}
             GROUP BY t.tag
             ORDER BY {order_by}"
        ),
        &params,
    )?;

    let (start, limit) = parse_pagination(req)?;
    let total = rows.len();
    let base_url = request_base_url(req);
    let page: Vec<Value> = rows
        .into_iter()
        .skip(start)
        .take(limit)
        .filter_map(|r| {
            let tag = r.get_str("tag")?.to_owned();
            let ty = r.get_i64("tag_type").unwrap_or(0);
            let num = r.get_i64("num_items").unwrap_or(0);
            Some(tag_envelope(&base_url, scope, &tag, ty, num))
        })
        .collect();
    Ok((json_response(200, &page), Some(total)))
}

fn tag_envelope(
    base_url: &str,
    scope: &LibraryScope,
    tag: &str,
    tag_type: i64,
    num_items: i64,
) -> Value {
    let encoded = encode_uri_component(tag);
    json!({
        "tag": tag,
        "links": {
            "self": {
                "href": format!("{base_url}{}/tags/{encoded}", scope.api_prefix),
                "type": "application/json"
            },
            "alternate": {
                "href": format!("{}/tags/{encoded}", scope.web_prefix),
                "type": "text/html"
            }
        },
        "meta": {
            "type": tag_type,
            "numItems": num_items
        }
    })
}

// -----------------------------------------------------------------------------
// Saved Searches
// -----------------------------------------------------------------------------

fn handle_searches_list(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    let searches = if scope.library_id == USER_LIBRARY {
        list_saved_searches(ctx.db)?
    } else {
        Vec::new()
    };

    let (start, limit) = parse_pagination(req)?;
    let total = searches.len();
    let page: Vec<SavedSearch> = searches.into_iter().skip(start).take(limit).collect();

    let format = requested_format(req);
    let base_url = request_base_url(req);
    let res = match format.as_str() {
        "json" => {
            let arr: Vec<Value> = page
                .iter()
                .map(|s| search_envelope(&base_url, scope, s))
                .collect();
            json_response(200, &arr)
        }
        "keys" => {
            let keys: Vec<&str> = page.iter().map(|s| s.key.as_str()).collect();
            text_response(200, "text/plain; charset=utf-8", keys.join("\n"))
        }
        "versions" => {
            let mut map = Map::new();
            for s in &page {
                map.insert(s.key.clone(), Value::from(0));
            }
            json_response(200, &Value::Object(map))
        }
        other => return Err(CoreError::http(400, format!("Unsupported format: {other}"))),
    };
    Ok((res, Some(total)))
}

fn handle_search_single(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    if key.is_empty() || scope.library_id != USER_LIBRARY {
        return Err(CoreError::http(404, "Saved search not found"));
    }
    let Some(search) = get_saved_search(ctx.db, key)? else {
        return Err(CoreError::http(404, "Saved search not found"));
    };
    let base_url = request_base_url(req);
    Ok((json_response(200, &search_envelope(&base_url, scope, &search)), None))
}

fn search_envelope(base_url: &str, scope: &LibraryScope, s: &SavedSearch) -> Value {
    let conditions: Vec<Value> = s
        .conditions
        .iter()
        .map(|c| {
            json!({
                "condition": c.field,
                "operator": c.operator.as_str(),
                "value": c.value
            })
        })
        .collect();
    json!({
        "key": s.key,
        "version": 0,
        "library": scope.library_json(),
        "links": {
            "self": {
                "href": format!("{base_url}{}/searches/{}", scope.api_prefix, s.key),
                "type": "application/json"
            },
            "alternate": {
                "href": format!("{}/searches/{}", scope.select_prefix, s.key),
                "type": "text/html"
            }
        },
        "data": {
            "key": s.key,
            "version": 0,
            "name": s.name,
            "conditions": conditions
        }
    })
}

// -----------------------------------------------------------------------------
// Item formatting (json, keys, versions, csljson, bibtex/biblatex) & include
// -----------------------------------------------------------------------------

fn parse_item_row(r: &SqlRow) -> ItemRow {
    let key = r.get_str("key").unwrap_or("").to_owned();
    let item_type = r.get_str("item_type").unwrap_or("").to_owned();
    let parent_key = r
        .get_str("parent_key")
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let title = r.get_str("title").unwrap_or("").to_owned();
    let creators_summary = r.get_str("creators_summary").unwrap_or("").to_owned();
    let year = r.get_i64("year");
    let date_added = r.get_str("date_added").unwrap_or("").to_owned();
    let date_modified = r.get_str("date_modified").unwrap_or("").to_owned();
    let version = r.get_i64("version").unwrap_or(0);
    let deleted = r.get_i64("deleted").unwrap_or(0) != 0;

    let mut data: Map<String, Value> = r
        .get_str("data")
        .and_then(|s| serde_json::from_str::<Map<String, Value>>(s).ok())
        .unwrap_or_default();
    data.entry("key").or_insert_with(|| Value::String(key.clone()));
    data.entry("itemType")
        .or_insert_with(|| Value::String(item_type.clone()));
    data.insert("version".to_owned(), Value::from(version));
    if !date_added.is_empty() {
        data.entry("dateAdded")
            .or_insert_with(|| Value::String(date_added.clone()));
    }
    if !date_modified.is_empty() {
        data.entry("dateModified")
            .or_insert_with(|| Value::String(date_modified.clone()));
    }
    if let Some(ref pk) = parent_key {
        data.insert("parentItem".to_owned(), Value::String(pk.clone()));
    }
    if deleted {
        data.insert("deleted".to_owned(), Value::from(1));
    }
    if !data.contains_key("relations") {
        data.insert("relations".to_owned(), Value::Object(Map::new()));
    }

    ItemRow {
        key,
        item_type,
        parent_key,
        title,
        creators_summary,
        year,
        version,
        data,
    }
}

fn format_items_response(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    mut items: Vec<ItemRow>,
) -> CoreResult<ApiResponse> {
    let format = requested_format(req);
    match format.as_str() {
        "keys" => {
            let keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
            Ok(text_response(200, "text/plain; charset=utf-8", keys.join("\n")))
        }
        "versions" => {
            let mut map = Map::new();
            for it in &items {
                map.insert(it.key.clone(), Value::from(it.version));
            }
            Ok(json_response(200, &Value::Object(map)))
        }
        "csljson" => {
            let csl_items: Vec<Value> = items
                .iter()
                .map(|it| Value::Object(item_to_csl(&Value::Object(it.data.clone()))))
                .collect();
            Ok(json_response(200, &json!({ "items": csl_items })))
        }
        "bibtex" | "biblatex" => {
            let bib_fmt = if format == "biblatex" {
                BbtExportFormat::BetterBiblatex
            } else {
                BbtExportFormat::BetterBibtex
            };
            let exported = export_items_bib(ctx.db, bib_fmt, &items)?;
            Ok(text_response(
                200,
                "application/x-bibtex; charset=utf-8",
                exported,
            ))
        }
        "bib" => {
            let vs = validate_api_style(ctx, req)?;
            let regular: Vec<Value> = items
                .into_iter()
                .filter(|it| !matches!(it.item_type.as_str(), "note" | "attachment" | "annotation"))
                .map(|it| Value::Object(it.data))
                .collect();
            let (_, bib) = format_api_cite(ctx, vs, &regular, true, false)?;
            Ok(text_response(200, "text/html; charset=utf-8", bib))
        }
        "json" => {
            let includes = parse_includes(req);
            let cite_style = if includes.contains("bib") || includes.contains("citation") {
                Some(validate_api_style(ctx, req)?)
            } else {
                None
            };
            let base_url = request_base_url(req);
            let ctx_maps = load_item_envelope_context(ctx, &mut items)?;
            let envelopes: Vec<Value> = items
                .into_iter()
                .map(|it| {
                    build_item_envelope(
                        ctx,
                        scope,
                        &base_url,
                        it,
                        &ctx_maps,
                        &includes,
                        cite_style,
                    )
                })
                .collect::<CoreResult<Vec<Value>>>()?;
            Ok(json_response(200, &envelopes))
        }
        other => Err(CoreError::http(400, format!("Unsupported format: {other}"))),
    }
}

fn format_single_item_response(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    item: ItemRow,
) -> CoreResult<ApiResponse> {
    let format = requested_format(req);
    match format.as_str() {
        "keys" => Ok(text_response(200, "text/plain; charset=utf-8", item.key)),
        "versions" => {
            let mut map = Map::new();
            map.insert(item.key, Value::from(item.version));
            Ok(json_response(200, &Value::Object(map)))
        }
        "csljson" => {
            let csl = Value::Object(item_to_csl(&Value::Object(item.data)));
            Ok(json_response(200, &json!({ "items": [csl] })))
        }
        "bibtex" | "biblatex" => {
            let bib_fmt = if format == "biblatex" {
                BbtExportFormat::BetterBiblatex
            } else {
                BbtExportFormat::BetterBibtex
            };
            let exported = export_items_bib(ctx.db, bib_fmt, &[item])?;
            Ok(text_response(
                200,
                "application/x-bibtex; charset=utf-8",
                exported,
            ))
        }
        "bib" => {
            let vs = validate_api_style(ctx, req)?;
            let regular = if matches!(item.item_type.as_str(), "note" | "attachment" | "annotation") {
                Vec::new()
            } else {
                vec![Value::Object(item.data)]
            };
            let (_, bib) = format_api_cite(ctx, vs, &regular, true, false)?;
            Ok(text_response(200, "text/html; charset=utf-8", bib))
        }
        "json" => {
            let includes = parse_includes(req);
            let cite_style = if includes.contains("bib") || includes.contains("citation") {
                Some(validate_api_style(ctx, req)?)
            } else {
                None
            };
            let base_url = request_base_url(req);
            let mut items = vec![item];
            let ctx_maps = load_item_envelope_context(ctx, &mut items)?;
            let it = items.into_iter().next().expect("single item");
            let env = build_item_envelope(
                ctx,
                scope,
                &base_url,
                it,
                &ctx_maps,
                &includes,
                cite_style,
            )?;
            Ok(json_response(200, &env))
        }
        other => Err(CoreError::http(400, format!("Unsupported format: {other}"))),
    }
}

fn export_items_bib(
    db: &dyn SqlBackend,
    fmt: BbtExportFormat,
    items: &[ItemRow],
) -> CoreResult<String> {
    let exportable: Vec<&ItemRow> = items
        .iter()
        .filter(|it| !matches!(it.item_type.as_str(), "note" | "attachment" | "annotation"))
        .collect();
    if exportable.is_empty() {
        return Ok(String::new());
    }
    let keys: Vec<&str> = exportable.iter().map(|it| it.key.as_str()).collect();
    let keys_json = serde_json::to_string(&keys)?;
    let mut tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db.query_rows(
        "SELECT item_key, tag FROM item_tags WHERE item_key IN (SELECT value FROM json_each(?))
         ORDER BY item_key, tag COLLATE NOCASE",
        &[SqlValue::Text(keys_json)],
    )? {
        if let (Some(ik), Some(t)) = (r.get_str("item_key"), r.get_str("tag")) {
            tags_by_item.entry(ik.to_owned()).or_default().push(t.to_owned());
        }
    }
    let bbt_items: Vec<BbtExportItem> = exportable
        .into_iter()
        .map(|it| BbtExportItem {
            data: Value::Object(it.data.clone()),
            tags: tags_by_item.remove(&it.key).unwrap_or_default(),
            note_html: None,
            files: None,
        })
        .collect();
    export_better_format(db, fmt, &bbt_items, &BibOptions::default())
}

struct EnclosureInfo {
    content_type: String,
    title: String,
    length: u64,
}

struct EnvelopeContextMaps {
    child_counts: HashMap<String, i64>,
    enclosures: HashMap<String, EnclosureInfo>,
}

fn load_item_envelope_context(
    ctx: &RouteCtx<'_>,
    items: &mut [ItemRow],
) -> CoreResult<EnvelopeContextMaps> {
    if items.is_empty() {
        return Ok(EnvelopeContextMaps {
            child_counts: HashMap::new(),
            enclosures: HashMap::new(),
        });
    }

    let keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
    let keys_json = serde_json::to_string(&keys)?;

    // Child counts
    let mut child_counts = HashMap::new();
    for r in ctx.db.query_rows(
        "SELECT parent_key, COUNT(*) AS n
         FROM items
         WHERE parent_key IN (SELECT value FROM json_each(?))
           AND deleted = 0 AND item_type <> 'annotation'
         GROUP BY parent_key",
        &[SqlValue::Text(keys_json.clone())],
    )? {
        if let Some(pk) = r.get_str("parent_key") {
            child_counts.insert(pk.to_owned(), r.get_i64("n").unwrap_or(0));
        }
    }

    // Ensure data.tags matches item_tags
    let mut tags_by_key: HashMap<String, Vec<Value>> = HashMap::new();
    for r in ctx.db.query_rows(
        "SELECT item_key, tag, type
         FROM item_tags
         WHERE item_key IN (SELECT value FROM json_each(?))
         ORDER BY tag COLLATE NOCASE",
        &[SqlValue::Text(keys_json.clone())],
    )? {
        if let (Some(ik), Some(tag)) = (r.get_str("item_key"), r.get_str("tag")) {
            let ty = r.get_i64("type").unwrap_or(0);
            let entry = if ty != 0 {
                json!({ "tag": tag, "type": ty })
            } else {
                json!({ "tag": tag })
            };
            tags_by_key.entry(ik.to_owned()).or_default().push(entry);
        }
    }

    // Ensure top-level data.collections matches collection_items
    let mut colls_by_key: HashMap<String, Vec<Value>> = HashMap::new();
    for r in ctx.db.query_rows(
        "SELECT item_key, collection_key
         FROM collection_items
         WHERE item_key IN (SELECT value FROM json_each(?))
         ORDER BY collection_key",
        &[SqlValue::Text(keys_json)],
    )? {
        if let (Some(ik), Some(ck)) = (r.get_str("item_key"), r.get_str("collection_key")) {
            colls_by_key
                .entry(ik.to_owned())
                .or_default()
                .push(Value::String(ck.to_owned()));
        }
    }

    // Attachment enclosures
    let mut enclosures = HashMap::new();
    let base_dir = effective_attachment_base_dir(ctx.db_path);
    for it in items.iter_mut() {
        if let Some(tags) = tags_by_key.remove(&it.key) {
            it.data.insert("tags".to_owned(), Value::Array(tags));
        } else if !it.data.contains_key("tags") {
            it.data.insert("tags".to_owned(), Value::Array(Vec::new()));
        }
        if it.parent_key.is_none() {
            if let Some(colls) = colls_by_key.remove(&it.key) {
                it.data
                    .insert("collections".to_owned(), Value::Array(colls));
            } else if !it.data.contains_key("collections") {
                it.data
                    .insert("collections".to_owned(), Value::Array(Vec::new()));
            }
        }
        if it.item_type == "attachment"
            && let Ok(Some(att)) = get_attachment_with_base(ctx.db, &it.key, base_dir.as_deref())
            && let Some(path) = att.path.as_deref().filter(|p| !p.is_empty())
            && let Ok(meta) = std::fs::metadata(path)
            && meta.is_file()
        {
            let ct = att
                .content_type
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| guess_content_type(path));
            let title = Path::new(path)
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&it.title)
                .to_owned();
            enclosures.insert(
                it.key.clone(),
                EnclosureInfo {
                    content_type: ct,
                    title,
                    length: meta.len(),
                },
            );
        }
    }

    Ok(EnvelopeContextMaps {
        child_counts,
        enclosures,
    })
}

fn requested_style_and_locale(req: &ApiRequest) -> CoreResult<(&str, Option<&str>)> {
    let style = req
        .query
        .get("style")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("apa");
    if style.starts_with('<') {
        return Err(CoreError::http(400, format!("Invalid style: {style}")));
    }
    let locale = req
        .query
        .get("locale")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    Ok((style, locale))
}

#[derive(Clone, Copy)]
struct ValidatedApiStyle<'a> {
    style: &'a str,
    locale: Option<&'a str>,
    has_bibliography: bool,
}

fn validate_api_style<'a>(
    ctx: &RouteCtx<'_>,
    req: &'a ApiRequest,
) -> CoreResult<ValidatedApiStyle<'a>> {
    let (style, locale) = requested_style_and_locale(req)?;
    let has_bibliography = ctx
        .ui_selection
        .cite_runtime()
        .validate_style(style, locale)
        .map_err(|e| CoreError::http(400, format!("Invalid style: {style} ({e})")))?;
    Ok(ValidatedApiStyle {
        style,
        locale,
        has_bibliography,
    })
}

fn format_api_cite(
    ctx: &RouteCtx<'_>,
    vs: ValidatedApiStyle<'_>,
    items: &[Value],
    want_bib: bool,
    want_citation: bool,
) -> CoreResult<(String, String)> {
    if items.is_empty() {
        return Ok((String::new(), String::new()));
    }
    let rt = ctx.ui_selection.cite_runtime();
    let engine = rt.document_engine();

    // Note-only styles (e.g. Bluebook) define no `<bibliography>`. Match Zotero by
    // falling back to an ordered list of formatted citations without a wasted batch
    // bibliography pass when only `bib` is requested for multiple items.
    if want_bib && !want_citation && !vs.has_bibliography && items.len() > 1 {
        let mut entries = Vec::with_capacity(items.len());
        for item in items {
            let one = rt
                .format_items_with_locale(
                    engine,
                    vs.style,
                    vs.locale,
                    std::slice::from_ref(item),
                    CiteOutputFormat::Html,
                )
                .map_err(|e| CoreError::http(400, format!("Invalid style: {} ({e})", vs.style)))?;
            if !one.citation.trim().is_empty() {
                entries.push(one.citation);
            }
        }
        if entries.is_empty() {
            return Err(CoreError::http(
                400,
                format!("Invalid style: {} (style produced no bibliography)", vs.style),
            ));
        }
        return Ok((
            String::new(),
            format!("<ol>\n\t<li>{}</li>\n</ol>", entries.join("</li>\n\t<li>")),
        ));
    }

    let formatted = rt
        .format_items_with_locale(engine, vs.style, vs.locale, items, CiteOutputFormat::Html)
        .map_err(|e| CoreError::http(400, format!("Invalid style: {} ({e})", vs.style)))?;

    let cit = formatted.citation;
    let mut bib = formatted.bibliography;

    if want_bib && bib.trim().is_empty() {
        if items.len() == 1 {
            if !cit.trim().is_empty() {
                bib = format!("<ol>\n\t<li>{cit}</li>\n</ol>");
            }
        } else {
            let mut entries = Vec::with_capacity(items.len());
            for item in items {
                let one = rt
                    .format_items_with_locale(
                        engine,
                        vs.style,
                        vs.locale,
                        std::slice::from_ref(item),
                        CiteOutputFormat::Html,
                    )
                    .map_err(|e| CoreError::http(400, format!("Invalid style: {} ({e})", vs.style)))?;
                if !one.citation.trim().is_empty() {
                    entries.push(one.citation);
                }
            }
            if !entries.is_empty() {
                bib = format!("<ol>\n\t<li>{}</li>\n</ol>", entries.join("</li>\n\t<li>"));
            }
        }
    }

    if want_citation && cit.trim().is_empty() {
        return Err(CoreError::http(
            400,
            format!("Invalid style: {} (style produced no citation)", vs.style),
        ));
    }
    if want_bib && bib.trim().is_empty() {
        return Err(CoreError::http(
            400,
            format!("Invalid style: {} (style produced no bibliography)", vs.style),
        ));
    }
    Ok((cit, bib))
}

fn build_item_envelope(
    ctx: &RouteCtx<'_>,
    scope: &LibraryScope,
    base_url: &str,
    it: ItemRow,
    maps: &EnvelopeContextMaps,
    includes: &HashSet<String>,
    cite_style: Option<ValidatedApiStyle<'_>>,
) -> CoreResult<Value> {
    let mut links = Map::new();
    links.insert(
        "self".to_owned(),
        json!({
            "href": format!("{base_url}{}/items/{}", scope.api_prefix, it.key),
            "type": "application/json"
        }),
    );
    links.insert(
        "alternate".to_owned(),
        json!({
            "href": format!("{}/items/{}", scope.select_prefix, it.key),
            "type": "text/html"
        }),
    );
    if let Some(ref pk) = it.parent_key {
        links.insert(
            "up".to_owned(),
            json!({
                "href": format!("{base_url}{}/items/{pk}", scope.api_prefix),
                "type": "application/json"
            }),
        );
    }
    if let Some(enc) = maps.enclosures.get(&it.key) {
        links.insert(
            "enclosure".to_owned(),
            json!({
                "href": format!("{base_url}{}/items/{}/file", scope.api_prefix, it.key),
                "type": enc.content_type,
                "title": enc.title,
                "length": enc.length
            }),
        );
    }

    let mut meta = Map::new();
    if !it.creators_summary.is_empty() {
        meta.insert(
            "creatorSummary".to_owned(),
            Value::String(it.creators_summary),
        );
    }
    if let Some(date_str) = it
        .data
        .get("date")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        meta.insert("parsedDate".to_owned(), Value::String(date_str.to_owned()));
    } else if let Some(y) = it.year {
        meta.insert("parsedDate".to_owned(), Value::String(y.to_string()));
    }
    let num_children = maps.child_counts.get(&it.key).copied().unwrap_or(0);
    meta.insert("numChildren".to_owned(), Value::from(num_children));

    let data_val = Value::Object(it.data);
    let mut env = Map::new();
    env.insert("key".to_owned(), Value::String(it.key));
    env.insert("version".to_owned(), Value::from(it.version));
    env.insert("library".to_owned(), scope.library_json());
    env.insert("links".to_owned(), Value::Object(links));
    env.insert("meta".to_owned(), Value::Object(meta));

    let want_csl = includes.contains("csljson");
    let want_citation = includes.contains("citation");
    let want_bib = includes.contains("bib");

    if want_csl {
        env.insert(
            "csljson".to_owned(),
            Value::Object(item_to_csl(&data_val)),
        );
    }
    if (want_citation || want_bib)
        && let Some(vs) = cite_style
    {
        let (cit, bib) = if matches!(it.item_type.as_str(), "note" | "attachment" | "annotation") {
            (String::new(), String::new())
        } else {
            format_api_cite(
                ctx,
                vs,
                std::slice::from_ref(&data_val),
                want_bib,
                want_citation,
            )?
        };
        if want_citation {
            env.insert("citation".to_owned(), Value::String(cit));
        }
        if want_bib {
            env.insert("bib".to_owned(), Value::String(bib));
        }
    }

    env.insert("data".to_owned(), data_val);

    Ok(Value::Object(env))
}

// -----------------------------------------------------------------------------
// Filter & Sort Helpers
// -----------------------------------------------------------------------------

fn apply_item_type_filter(
    raw: &str,
    where_parts: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
) -> CoreResult<()> {
    let tokens: Vec<&str> = raw
        .split("||")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return Ok(());
    }

    let negated = tokens[0].starts_with('-');
    let mut types: Vec<String> = Vec::with_capacity(tokens.len());
    for tok in tokens {
        let clean = tok.strip_prefix('-').unwrap_or(tok).trim();
        if !clean.is_empty() {
            types.push(clean.to_owned());
        }
    }
    if types.is_empty() {
        return Ok(());
    }

    let placeholders = vec!["?"; types.len()].join(", ");
    if negated {
        where_parts.push(format!("i.item_type NOT IN ({placeholders})"));
    } else {
        where_parts.push(format!("i.item_type IN ({placeholders})"));
    }
    for t in types {
        params.push(SqlValue::Text(t));
    }
    Ok(())
}

fn apply_tag_filter(raw: &str, where_parts: &mut Vec<String>, params: &mut Vec<SqlValue>) {
    let tokens: Vec<&str> = raw
        .split("||")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return;
    }

    let negated = tokens[0].starts_with('-');
    let mut tags: Vec<String> = Vec::with_capacity(tokens.len());
    for tok in tokens {
        let clean = tok.strip_prefix('-').unwrap_or(tok).trim();
        if !clean.is_empty() {
            tags.push(clean.to_owned());
        }
    }
    if tags.is_empty() {
        return;
    }

    let placeholders = vec!["?"; tags.len()].join(", ");
    if negated {
        where_parts.push(format!(
            "NOT EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = i.key AND t.tag IN ({placeholders}))"
        ));
    } else {
        where_parts.push(format!(
            "EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = i.key AND t.tag IN ({placeholders}))"
        ));
    }
    for t in tags {
        params.push(SqlValue::Text(t));
    }
}

fn apply_search_filter(
    q: &str,
    qmode: &str,
    quick_all: bool,
    where_parts: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
) -> CoreResult<()> {
    match qmode {
        "titleCreatorYear" => {
            for term in search_terms(q).take(MAX_QUICK_TERMS) {
                let like = SqlValue::Text(format!("%{}%", like_escape(term)));
                for _ in 0..4 {
                    params.push(like.clone());
                }
                let creators = creator_name_match(term, quick_all, params);
                where_parts.push(format!(
                    "(i.title LIKE ? {LIKE_ESCAPE}
                      OR i.creators_summary LIKE ? {LIKE_ESCAPE}
                      OR CAST(i.year AS TEXT) LIKE ? {LIKE_ESCAPE}
                      OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? {LIKE_ESCAPE})
                      OR {creators})"
                ));
            }
            Ok(())
        }
        "everything" | "fields" => {
            let everything = qmode == "everything";
            for term in search_terms(q).take(MAX_QUICK_TERMS) {
                let clean = term.replace('\0', "");
                if clean.is_empty() {
                    continue;
                }
                let like = SqlValue::Text(format!("%{}%", like_escape(&clean)));
                let mut arms = Vec::with_capacity(5);
                // JSON text fields + creators
                for _ in 0..5 {
                    params.push(like.clone());
                }
                arms.push(format!(
                    "(EXISTS (SELECT 1 FROM json_each(i.data) j WHERE j.type = 'text' AND j.key NOT IN {ANY_SKIP} AND j.value LIKE ? {LIKE_ESCAPE})
                      OR EXISTS (SELECT 1 FROM json_each(i.data, '$.creators') j
                                 WHERE json_extract(j.value, '$.lastName') LIKE ? {LIKE_ESCAPE}
                                    OR json_extract(j.value, '$.firstName') LIKE ? {LIKE_ESCAPE}
                                    OR json_extract(j.value, '$.name') LIKE ? {LIKE_ESCAPE}
                                    OR trim(COALESCE(json_extract(j.value, '$.firstName'), '') || ' ' || COALESCE(json_extract(j.value, '$.lastName'), '')) LIKE ? {LIKE_ESCAPE}))"
                ));
                // BBT keys
                params.push(like.clone());
                arms.push(format!(
                    "i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? {LIKE_ESCAPE})"
                ));
                // Tags
                params.push(like.clone());
                arms.push(format!(
                    "EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = i.key AND t.tag LIKE ? {LIKE_ESCAPE})"
                ));
                // Fulltext (attachment itself or parent's child attachments)
                if everything {
                    params.push(like.clone());
                    params.push(like);
                    arms.push(format!(
                        "i.key IN (SELECT attachment_key FROM fulltext WHERE content LIKE ? {LIKE_ESCAPE})"
                    ));
                    arms.push(format!(
                        "EXISTS (SELECT 1 FROM items c JOIN fulltext f ON f.attachment_key = c.key WHERE c.parent_key = i.key AND c.deleted = 0 AND f.content LIKE ? {LIKE_ESCAPE})"
                    ));
                }
                where_parts.push(format!("({})", arms.join(" OR ")));
            }
            Ok(())
        }
        other => Err(CoreError::http(400, format!("Invalid qmode: {other}"))),
    }
}

fn resolve_item_sort(req: &ApiRequest) -> CoreResult<String> {
    let sort_raw = req
        .query
        .get("sort")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let default_dir = match sort_raw {
        Some("title" | "creator" | "itemType") => "asc",
        _ => "desc",
    };
    let dir = parse_direction(req, default_dir)?;
    let sort_key = sort_raw.unwrap_or("dateModified");
    let expr = match sort_key {
        "dateModified" => "i.date_modified".to_owned(),
        "dateAdded" => "i.date_added".to_owned(),
        "title" => "i.title COLLATE NOCASE".to_owned(),
        "creator" => "i.creators_summary COLLATE NOCASE".to_owned(),
        "itemType" => "i.item_type COLLATE NOCASE".to_owned(),
        "year" => return Ok(format!("(i.year IS NULL), i.year {dir}, i.key {dir}")),
        "date" => {
            return Ok(format!(
                "(i.year IS NULL AND NULLIF(json_extract(i.data, '$.date'), '') IS NULL), i.year {dir}, COALESCE(json_extract(i.data, '$.date'), '') {dir}, i.key {dir}"
            ));
        }
        "key" => "i.key".to_owned(),
        other => {
            let Some(field) = canonical_field(other) else {
                return Err(CoreError::http(400, format!("Invalid sort field: {other}")));
            };
            return Ok(format!(
                "(NULLIF(json_extract(i.data, '$.{field}'), '') IS NULL), json_extract(i.data, '$.{field}') COLLATE NOCASE {dir}, i.key {dir}"
            ));
        }
    };
    Ok(format!("{expr} {dir}, i.key {dir}"))
}

fn sort_collections(req: &ApiRequest, colls: &mut [Collection]) -> CoreResult<()> {
    let sort_raw = req
        .query
        .get("sort")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("title");
    let default_dir = if sort_raw == "title" { "asc" } else { "desc" };
    let dir = parse_direction(req, default_dir)?;
    let asc = dir == "asc";
    colls.sort_by(|a, b| {
        let ord = match sort_raw {
            "numItems" => a.item_count.cmp(&b.item_count).then_with(|| a.key.cmp(&b.key)),
            _ => a
                .name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.key.cmp(&b.key)),
        };
        if asc { ord } else { ord.reverse() }
    });
    Ok(())
}

// -----------------------------------------------------------------------------
// Write Endpoints (Items, Collections, Tags, Synced Settings)
// -----------------------------------------------------------------------------

fn handle_post_items(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    current_ver: i64,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, current_ver)?;

    let includes = parse_includes(req);
    let cite_style = if includes.contains("bib") || includes.contains("citation") {
        Some(validate_api_style(ctx, req)?)
    } else {
        None
    };

    let body = read_json_body(req)?;
    let entries: Vec<Value> = match body {
        Value::Array(arr) => arr,
        Value::Object(_) => vec![body],
        _ => return Err(CoreError::http(400, "Body must be a JSON array or object")),
    };

    let mut body_cv: Option<String> = extract_client_version(req);
    let mut created: Vec<(String, ItemRow)> = Vec::new();
    let mut failed = Map::new();

    for (idx, entry) in entries.into_iter().enumerate() {
        let idx_str = idx.to_string();
        let Some(mut obj) = entry.as_object().cloned() else {
            failed.insert(
                idx_str,
                json!({ "code": 400, "message": "Item must be a JSON object" }),
            );
            continue;
        };

        if let Some(cv_val) = obj.remove("clientVersion")
            && body_cv.is_none()
            && let Some(cv_str) = cv_val.as_str()
        {
            body_cv = sanitize_client_version(cv_str);
        }

        let client_key = match obj.remove("key") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                if !is_valid_key(&s) {
                    failed.insert(
                        idx_str,
                        json!({ "code": 400, "message": "Invalid item key: must be 8 alphanumeric characters" }),
                    );
                    continue;
                }
                Some(s)
            }
            Some(_) => {
                failed.insert(
                    idx_str,
                    json!({ "code": 400, "message": "Invalid item key: must be 8 alphanumeric characters" }),
                );
                continue;
            }
        };

        match create_item(
            ctx.db,
            &obj,
            Some(scope.library_id),
            CreateItemOptions {
                key: client_key,
                now_iso: None,
            },
        ) {
            Ok(detail) => {
                let row = item_row_from_detail(detail, current_ver);
                created.push((idx_str, row));
            }
            Err(e) => {
                let (code, msg) = core_err_status_msg(&e);
                failed.insert(idx_str, json!({ "code": code, "message": msg }));
            }
        }
    }

    let mut new_ver = current_ver;
    let mut successful = Map::new();
    let cv_out = if !created.is_empty() {
        let keys: Vec<&str> = created.iter().map(|(_, r)| r.key.as_str()).collect();
        index_for_search(ctx.db, &keys);
        new_ver = next_library_version(ctx.db, scope.library_id)?;
        let keys_json = serde_json::to_string(&keys)?;
        ctx.db.execute(
            "UPDATE items
             SET version = ?, data = json_set(data, '$.version', ?)
             WHERE key IN (SELECT value FROM json_each(?)) AND library_id = ?",
            &[
                SqlValue::Integer(new_ver),
                SqlValue::Integer(new_ver),
                SqlValue::Text(keys_json),
                SqlValue::Integer(scope.library_id),
            ],
        )?;

        let mut indices = Vec::with_capacity(created.len());
        let mut rows = Vec::with_capacity(created.len());
        for (idx_str, mut r) in created {
            r.version = new_ver;
            r.data.insert("version".to_owned(), Value::from(new_ver));
            indices.push(idx_str);
            rows.push(r);
        }

        let base_url = request_base_url(req);
        let ctx_maps = load_item_envelope_context(ctx, &mut rows)?;
        for (idx_str, it) in indices.into_iter().zip(rows) {
            let env = build_item_envelope(
                ctx,
                scope,
                &base_url,
                it,
                &ctx_maps,
                &includes,
                cite_style,
            )?;
            successful.insert(idx_str, env);
        }
        body_cv
    } else {
        None
    };

    let resp = multi_write_response(successful, failed);
    Ok((resp, new_ver, cv_out))
}

/// Zotero's answer to a write of several objects: `successful` has each new object and `success`
/// only its key. Programs look at either.
fn multi_write_response(successful: Map<String, Value>, failed: Map<String, Value>) -> ApiResponse {
    let success: Map<String, Value> = successful
        .iter()
        .map(|(index, object)| (index.clone(), object["key"].clone()))
        .collect();
    json_response(
        200,
        &json!({
            "successful": successful,
            "success": success,
            "unchanged": {},
            "failed": failed
        }),
    )
}

fn handle_put_or_patch_item(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
    replace: bool,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Item not found"));
    }
    let rows = ctx.db.query_rows(
        "SELECT version, data, parent_key, deleted
         FROM items
         WHERE key = ? AND library_id = ? AND item_type <> 'annotation'",
        &[SqlValue::Text(key.to_owned()), SqlValue::Integer(scope.library_id)],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "Item not found"));
    };
    let existing_ver = row.get_i64("version").unwrap_or(0);
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, existing_ver)?;

    let body = read_json_body(req)?;
    let Some(mut map) = body.as_object().cloned() else {
        return Err(CoreError::http(400, "Body must be a JSON object"));
    };

    let mut cv = extract_client_version(req);
    if let Some(cv_val) = map.remove("clientVersion")
        && cv.is_none()
        && let Some(cv_str) = cv_val.as_str()
    {
        cv = sanitize_client_version(cv_str);
    }

    let new_ver = next_library_version(ctx.db, scope.library_id)?;
    if replace {
        let existing_data: Map<String, Value> = row
            .get_str("data")
            .and_then(|s| serde_json::from_str::<Map<String, Value>>(s).ok())
            .unwrap_or_default();
        let existing_parent = row.get_str("parent_key").filter(|s| !s.is_empty());
        let existing_deleted = row.get_i64("deleted").unwrap_or(0) != 0;
        put_item_replace(
            ctx.db,
            scope,
            key,
            &map,
            &existing_data,
            existing_parent,
            existing_deleted,
            new_ver,
        )?;
    } else {
        patch_item_at(ctx.db, key, &map, None)?;
        ctx.db.execute(
            "UPDATE items SET version = ?, data = json_set(data, '$.version', ?) WHERE key = ? AND library_id = ?",
            &[
                SqlValue::Integer(new_ver),
                SqlValue::Integer(new_ver),
                SqlValue::Text(key.to_owned()),
                SqlValue::Integer(scope.library_id),
            ],
        )?;
    }
    index_for_search(ctx.db, &[key]);

    Ok((no_content(), new_ver, cv))
}

#[allow(clippy::too_many_arguments)]
fn put_item_replace(
    db: &dyn SqlBackend,
    scope: &LibraryScope,
    key: &str,
    body: &Map<String, Value>,
    existing_data: &Map<String, Value>,
    existing_parent: Option<&str>,
    existing_deleted: bool,
    new_version: i64,
) -> CoreResult<()> {
    let mut check_fields = Map::new();
    for (k, v) in body {
        if k != "itemType" {
            check_fields.insert(k.clone(), v.clone());
        }
    }
    assert_item_shape(&check_fields)?;

    let item_type = match body.get("itemType") {
        None => existing_data
            .get("itemType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        Some(Value::String(s)) if !s.is_empty() => {
            if !has_item_type(s) {
                return Err(CoreError::http(400, format!("unknown itemType: {s}")));
            }
            s.clone()
        }
        Some(_) => return Err(CoreError::http(400, "itemType must be a non-empty string")),
    };

    let tags = parse_normalized_tags(body.get("tags"));
    let mut collections = Vec::new();
    if existing_parent.is_none()
        && let Some(arr) = body.get("collections").and_then(Value::as_array)
    {
        let mut seen = HashSet::new();
        for v in arr {
            let Some(ck) = v.as_str() else {
                continue;
            };
            if !seen.insert(ck.to_owned()) || !collection_exists(db, ck)? {
                continue;
            }
            if library_of_collection(db, ck)? != Some(scope.library_id) {
                return Err(CoreError::http(
                    400,
                    format!("collection {ck} is in another library than the item"),
                ));
            }
            collections.push(ck.to_owned());
        }
    }

    let now = resolve_now_iso(db, None);
    let mut data = Map::new();
    data.insert("key".to_owned(), Value::String(key.to_owned()));
    data.insert("itemType".to_owned(), Value::String(item_type.clone()));
    if let Some(da) = existing_data.get("dateAdded") {
        data.insert("dateAdded".to_owned(), da.clone());
    }
    if let Some(p) = existing_parent {
        data.insert("parentItem".to_owned(), Value::String(p.to_owned()));
    }
    for (k, v) in body {
        if matches!(
            k.as_str(),
            "key"
                | "itemType"
                | "dateAdded"
                | "dateModified"
                | "parentItem"
                | "version"
                | "tags"
                | "collections"
                | "deleted"
        ) {
            continue;
        }
        data.insert(k.clone(), v.clone());
    }
    data.insert("dateModified".to_owned(), Value::String(now.clone()));
    data.insert("version".to_owned(), Value::from(new_version));

    let tags_json: Vec<Value> = tags
        .iter()
        .map(|(tag, ty)| {
            if *ty != 0 {
                json!({ "tag": tag, "type": ty })
            } else {
                json!({ "tag": tag })
            }
        })
        .collect();
    data.insert("tags".to_owned(), Value::Array(tags_json));
    data.insert(
        "collections".to_owned(),
        Value::Array(collections.iter().cloned().map(Value::String).collect()),
    );
    if !data.get("relations").is_some_and(Value::is_object) {
        data.insert("relations".to_owned(), Value::Object(Map::new()));
    }

    let deleted_flag = match body.get("deleted") {
        Some(v) => json_is_truthy(Some(v)),
        None => existing_deleted,
    };
    if deleted_flag {
        data.insert("deleted".to_owned(), Value::from(1));
    }

    if item_type == "attachment"
        && data
            .get("linkMode")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        data.insert("linkMode".to_owned(), Value::String("linked_url".to_owned()));
    }

    let cols = derive_columns(&data);
    let data_json = serde_json::to_string(&data)?;

    in_tx(db, || {
        db.execute(
            "DELETE FROM item_tags WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        for (tag, ty) in &tags {
            db.execute(
                "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Text(tag.clone()),
                    SqlValue::Integer(*ty),
                ],
            )?;
        }

        db.execute(
            "DELETE FROM collection_items WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        for ck in &collections {
            db.execute(
                "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                &[SqlValue::Text(ck.clone()), SqlValue::Text(key.to_owned())],
            )?;
        }

        db.execute(
            "UPDATE items
             SET data = ?, item_type = ?, title = ?, creators_summary = ?, year = ?,
                 publication = ?, date_modified = ?, deleted = ?, version = ?
             WHERE key = ? AND library_id = ?",
            &[
                SqlValue::Text(data_json),
                SqlValue::Text(item_type.clone()),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(now),
                SqlValue::Integer(i64::from(deleted_flag)),
                SqlValue::Integer(new_version),
                SqlValue::Text(key.to_owned()),
                SqlValue::Integer(scope.library_id),
            ],
        )?;

        if item_type == "attachment" {
            let has_att = !db
                .query_rows(
                    "SELECT 1 FROM attachments WHERE item_key = ?",
                    &[SqlValue::Text(key.to_owned())],
                )?
                .is_empty();
            let lm = data.get("linkMode").and_then(Value::as_str).unwrap_or("linked_url");
            let ct = data.get("contentType").and_then(Value::as_str);
            let url = data.get("url").and_then(Value::as_str);
            if has_att {
                update_attachment_fields(db, key, Some(lm), Some(ct), Some(url))?;
            } else {
                insert_attachment_row(db, key, lm, ct, None, url)?;
            }
        }
        Ok(())
    })
}

/// Updates the full-text search after a write. The write is saved by now, so an item that cannot
/// be indexed is no reason to fail.
fn index_for_search(db: &dyn SqlBackend, keys: &[&str]) {
    if let Err(err) = index_items(db, keys) {
        log::warn!("zn-services: could not index items: {err}");
    }
}

fn trash_items(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<()> {
    let trashed = set_items_deleted(db, keys, true)?;
    // Search leaves out items in the trash by itself, but not the text of a parent's notes and files.
    let parents: Vec<&str> = trashed.iter().filter_map(|item| item.parent_key.as_deref()).collect();
    index_for_search(db, &parents);
    Ok(())
}

fn handle_delete_item_single(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Item not found"));
    }
    let rows = ctx.db.query_rows(
        "SELECT version FROM items WHERE key = ? AND library_id = ? AND item_type <> 'annotation'",
        &[SqlValue::Text(key.to_owned()), SqlValue::Integer(scope.library_id)],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "Item not found"));
    };
    let existing_ver = row.get_i64("version").unwrap_or(0);
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, existing_ver)?;

    trash_items(ctx.db, &[key.to_owned()])?;
    let new_ver = next_library_version(ctx.db, scope.library_id)?;
    ctx.db.execute(
        "UPDATE items SET version = ?, data = json_set(data, '$.version', ?) WHERE key = ? AND library_id = ?",
        &[
            SqlValue::Integer(new_ver),
            SqlValue::Integer(new_ver),
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(scope.library_id),
        ],
    )?;

    Ok((no_content(), new_ver, extract_client_version(req)))
}

fn handle_delete_items_batch(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    current_ver: i64,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, current_ver)?;

    let raw = req
        .query
        .get("itemKey")
        .map(String::as_str)
        .unwrap_or("");
    let keys = split_unique_csv(raw);
    if keys.is_empty() {
        return Err(CoreError::http(400, "itemKey query parameter is required"));
    }

    let keys_json = serde_json::to_string(&keys)?;
    let rows = ctx.db.query_rows(
        "SELECT key FROM items
         WHERE library_id = ? AND item_type <> 'annotation'
           AND key IN (SELECT value FROM json_each(?))",
        &[SqlValue::Integer(scope.library_id), SqlValue::Text(keys_json)],
    )?;
    let valid_keys: Vec<String> = rows
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();

    if valid_keys.is_empty() {
        return Ok((no_content(), current_ver, extract_client_version(req)));
    }

    trash_items(ctx.db, &valid_keys)?;
    let new_ver = next_library_version(ctx.db, scope.library_id)?;
    let valid_json = serde_json::to_string(&valid_keys)?;
    ctx.db.execute(
        "UPDATE items
         SET version = ?, data = json_set(data, '$.version', ?)
         WHERE key IN (SELECT value FROM json_each(?)) AND library_id = ?",
        &[
            SqlValue::Integer(new_ver),
            SqlValue::Integer(new_ver),
            SqlValue::Text(valid_json),
            SqlValue::Integer(scope.library_id),
        ],
    )?;

    Ok((no_content(), new_ver, extract_client_version(req)))
}

fn handle_post_collections(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    current_ver: i64,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, current_ver)?;

    let body = read_json_body(req)?;
    let entries: Vec<Value> = match body {
        Value::Array(arr) => arr,
        Value::Object(_) => vec![body],
        _ => return Err(CoreError::http(400, "Body must be a JSON array or object")),
    };

    let mut body_cv = extract_client_version(req);
    let mut created: Vec<(String, Collection)> = Vec::new();
    let mut failed = Map::new();

    for (idx, entry) in entries.into_iter().enumerate() {
        let idx_str = idx.to_string();
        let Some(obj) = entry.as_object() else {
            failed.insert(
                idx_str,
                json!({ "code": 400, "message": "Collection must be a JSON object" }),
            );
            continue;
        };

        if body_cv.is_none()
            && let Some(cv_str) = obj.get("clientVersion").and_then(Value::as_str)
        {
            body_cv = sanitize_client_version(cv_str);
        }

        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            failed.insert(
                idx_str,
                json!({ "code": 400, "message": "Collection name is required" }),
            );
            continue;
        };

        let parent_key = match parse_parent_collection_field(obj, false) {
            Ok(Some(p)) => p,
            Ok(None) => None,
            Err(e) => {
                let (code, msg) = core_err_status_msg(&e);
                failed.insert(idx_str, json!({ "code": code, "message": msg }));
                continue;
            }
        };

        let client_key = match obj.get("key") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                if !is_valid_key(s) {
                    failed.insert(
                        idx_str,
                        json!({ "code": 400, "message": "Invalid collection key: must be 8 alphanumeric characters" }),
                    );
                    continue;
                }
                Some(s.clone())
            }
            Some(_) => {
                failed.insert(
                    idx_str,
                    json!({ "code": 400, "message": "Invalid collection key: must be 8 alphanumeric characters" }),
                );
                continue;
            }
        };

        match create_collection(
            ctx.db,
            name,
            parent_key.as_deref(),
            Some(scope.library_id),
            CreateCollectionOptions { key: client_key },
        ) {
            Ok(coll) => created.push((idx_str, coll)),
            Err(e) => {
                let (code, msg) = core_err_status_msg(&e);
                failed.insert(idx_str, json!({ "code": code, "message": msg }));
            }
        }
    }

    let mut new_ver = current_ver;
    let mut successful = Map::new();
    let cv_out = if !created.is_empty() {
        new_ver = next_library_version(ctx.db, scope.library_id)?;
        let keys: Vec<&str> = created.iter().map(|(_, c)| c.key.as_str()).collect();
        let keys_json = serde_json::to_string(&keys)?;
        ctx.db.execute(
            "UPDATE collections SET version = ? WHERE key IN (SELECT value FROM json_each(?)) AND library_id = ?",
            &[
                SqlValue::Integer(new_ver),
                SqlValue::Text(keys_json),
                SqlValue::Integer(scope.library_id),
            ],
        )?;
        let base_url = request_base_url(req);
        for (idx_str, coll) in created {
            successful.insert(
                idx_str,
                collection_envelope(&base_url, scope, &coll, new_ver, 0),
            );
        }
        body_cv
    } else {
        None
    };

    let resp = multi_write_response(successful, failed);
    Ok((resp, new_ver, cv_out))
}

fn handle_put_or_patch_collection(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
    replace: bool,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Collection not found"));
    }
    let rows = ctx.db.query_rows(
        "SELECT version FROM collections WHERE key = ? AND library_id = ?",
        &[SqlValue::Text(key.to_owned()), SqlValue::Integer(scope.library_id)],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "Collection not found"));
    };
    let existing_ver = row.get_i64("version").unwrap_or(0);
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, existing_ver)?;

    let body = read_json_body(req)?;
    let Some(obj) = body.as_object() else {
        return Err(CoreError::http(400, "Body must be a JSON object"));
    };

    let mut cv = extract_client_version(req);
    if cv.is_none()
        && let Some(cv_str) = obj.get("clientVersion").and_then(Value::as_str)
    {
        cv = sanitize_client_version(cv_str);
    }

    let name = match obj.get("name") {
        None if replace => return Err(CoreError::http(400, "Collection name is required")),
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(CoreError::http(400, "name must be a string")),
    };
    let parent_key = parse_parent_collection_field(obj, replace)?;

    update_collection(ctx.db, key, UpdateCollectionPatch { name, parent_key })?;
    let new_ver = next_library_version(ctx.db, scope.library_id)?;
    ctx.db.execute(
        "UPDATE collections SET version = ? WHERE key = ? AND library_id = ?",
        &[
            SqlValue::Integer(new_ver),
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(scope.library_id),
        ],
    )?;

    Ok((no_content(), new_ver, cv))
}

fn handle_delete_collection_single(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Collection not found"));
    }
    let rows = ctx.db.query_rows(
        "SELECT version FROM collections WHERE key = ? AND library_id = ?",
        &[SqlValue::Text(key.to_owned()), SqlValue::Integer(scope.library_id)],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "Collection not found"));
    };
    let existing_ver = row.get_i64("version").unwrap_or(0);
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, existing_ver)?;

    delete_collection(ctx.db, key)?;
    let new_ver = next_library_version(ctx.db, scope.library_id)?;
    Ok((no_content(), new_ver, extract_client_version(req)))
}

fn handle_delete_collections_batch(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    current_ver: i64,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, current_ver)?;

    let raw = req
        .query
        .get("collectionKey")
        .map(String::as_str)
        .unwrap_or("");
    let keys = split_unique_csv(raw);
    if keys.is_empty() {
        return Err(CoreError::http(
            400,
            "collectionKey query parameter is required",
        ));
    }

    let mut deleted_any = false;
    for k in keys {
        let rows = ctx.db.query_rows(
            "SELECT 1 FROM collections WHERE key = ? AND library_id = ?",
            &[SqlValue::Text(k.clone()), SqlValue::Integer(scope.library_id)],
        )?;
        if !rows.is_empty() {
            delete_collection(ctx.db, &k)?;
            deleted_any = true;
        }
    }

    let new_ver = if deleted_any {
        next_library_version(ctx.db, scope.library_id)?
    } else {
        current_ver
    };
    Ok((no_content(), new_ver, extract_client_version(req)))
}

fn handle_delete_tags(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    current_ver: i64,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    let expected = parse_if_unmodified_since(req)?;
    check_version_precondition(expected, current_ver)?;

    let raw = req.query.get("tag").map(String::as_str).unwrap_or("");
    let mut seen = HashSet::new();
    let tags: Vec<String> = raw
        .split("||")
        .map(str::trim)
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .map(str::to_owned)
        .collect();
    if tags.is_empty() {
        return Err(CoreError::http(400, "tag query parameter is required"));
    }

    let tags_json = serde_json::to_string(&tags)?;
    let now = resolve_now_iso(ctx.db, None);
    let (new_ver, affected_keys) = in_tx(ctx.db, || {
        let affected_rows = ctx.db.query_rows(
            "SELECT DISTINCT t.item_key
             FROM item_tags t
             JOIN items i ON i.key = t.item_key
             WHERE i.library_id = ? AND t.tag IN (SELECT value FROM json_each(?))",
            &[SqlValue::Integer(scope.library_id), SqlValue::Text(tags_json.clone())],
        )?;
        let affected_keys: Vec<String> = affected_rows
            .into_iter()
            .filter_map(|r| r.get_str("item_key").map(str::to_owned))
            .collect();
        if affected_keys.is_empty() {
            return Ok((current_ver, affected_keys));
        }

        ctx.db.execute(
            "DELETE FROM item_tags
             WHERE tag IN (SELECT value FROM json_each(?))
               AND item_key IN (SELECT key FROM items WHERE library_id = ?)",
            &[SqlValue::Text(tags_json), SqlValue::Integer(scope.library_id)],
        )?;

        let ver = next_library_version(ctx.db, scope.library_id)?;
        let affected_json = serde_json::to_string(&affected_keys)?;
        let mut remaining_by_key: HashMap<String, Vec<Value>> = HashMap::new();
        for r in ctx.db.query_rows(
            "SELECT item_key, tag, type
             FROM item_tags
             WHERE item_key IN (SELECT value FROM json_each(?))
             ORDER BY tag COLLATE NOCASE",
            &[SqlValue::Text(affected_json)],
        )? {
            if let (Some(ik), Some(tag)) = (r.get_str("item_key"), r.get_str("tag")) {
                let ty = r.get_i64("type").unwrap_or(0);
                let entry = if ty != 0 {
                    json!({ "tag": tag, "type": ty })
                } else {
                    json!({ "tag": tag })
                };
                remaining_by_key.entry(ik.to_owned()).or_default().push(entry);
            }
        }

        for ik in &affected_keys {
            let rem = remaining_by_key.remove(ik).unwrap_or_default();
            let rem_json = serde_json::to_string(&rem)?;
            ctx.db.execute(
                "UPDATE items
                 SET data = json_set(data, '$.tags', json(?), '$.dateModified', ?, '$.version', ?),
                     date_modified = ?,
                     version = ?
                 WHERE key = ? AND library_id = ?",
                &[
                    SqlValue::Text(rem_json),
                    SqlValue::Text(now.clone()),
                    SqlValue::Integer(ver),
                    SqlValue::Text(now.clone()),
                    SqlValue::Integer(ver),
                    SqlValue::Text(ik.clone()),
                    SqlValue::Integer(scope.library_id),
                ],
            )?;
        }
        Ok((ver, affected_keys))
    })?;
    index_for_search(ctx.db, &affected_keys.iter().map(String::as_str).collect::<Vec<_>>());

    Ok((no_content(), new_ver, extract_client_version(req)))
}

// -----------------------------------------------------------------------------
// Synced Settings & Deleted Feed
// -----------------------------------------------------------------------------

fn settings_meta_key(library_id: i64) -> String {
    format!("zotero_synced_settings_meta:{library_id}")
}

fn deleted_settings_meta_key(library_id: i64) -> String {
    format!("zotero_deleted_settings:{library_id}")
}

fn is_zotero_item_key_8(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_group_scope_token(s: &str) -> bool {
    s.strip_prefix('g')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn is_user_or_group_scope_token(s: &str) -> bool {
    s == "u" || is_group_scope_token(s)
}

/// Zotero's synced-settings allowlist (so unknown names fail with 400 as in Zotero).
fn is_allowed_zotero_setting(key: &str) -> bool {
    if matches!(
        key,
        "attachmentRenameTemplate"
            | "autoRenameFiles"
            | "autoRenameFilesFileTypes"
            | "feeds"
            | "tagColors"
            | "readerCustomThemes"
    ) {
        return true;
    }
    if let Some(rest) = key
        .strip_prefix("lastPageIndex_")
        .or_else(|| key.strip_prefix("lastReadAloudPosition_"))
        && let Some((scope, item_key)) = rest.split_once('_')
    {
        return is_user_or_group_scope_token(scope) && is_zotero_item_key_8(item_key);
    }
    if let Some(rest) = key.strip_prefix("lastRead_")
        && let Some((scope, item_key)) = rest.split_once('_')
    {
        return is_group_scope_token(scope) && is_zotero_item_key_8(item_key);
    }
    false
}

fn validate_setting_key_supported(key: &str) -> CoreResult<()> {
    if !is_allowed_zotero_setting(key) {
        return Err(CoreError::http(400, format!("Invalid setting '{key}'")));
    }
    if key != "tagColors" {
        return Err(CoreError::http(
            501,
            format!(
                "Setting '{key}' is not supported by Zinc yet and would not sync to Zotero or zotero.org"
            ),
        ));
    }
    Ok(())
}

fn tag_colors_to_api_value(colors: &[TagColor]) -> Value {
    Value::Array(
        colors
            .iter()
            .map(|c| json!({ "name": c.name, "color": c.color }))
            .collect(),
    )
}

fn load_tracked_settings_meta(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Map<String, Value>> {
    let key = settings_meta_key(library_id);
    let rows = db.query_rows(
        "SELECT value FROM meta WHERE name = ?",
        &[SqlValue::Text(key)],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("value")) else {
        return Ok(Map::new());
    };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Ok(Map::new()),
    }
}

fn load_deleted_settings(db: &dyn SqlBackend, library_id: i64) -> CoreResult<BTreeMap<String, i64>> {
    let key = deleted_settings_meta_key(library_id);
    let rows = db.query_rows(
        "SELECT value FROM meta WHERE name = ?",
        &[SqlValue::Text(key)],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("value")) else {
        return Ok(BTreeMap::new());
    };
    match serde_json::from_str::<BTreeMap<String, i64>>(raw) {
        Ok(map) => Ok(map),
        Err(_) => Ok(BTreeMap::new()),
    }
}

/// Read-only view of Zinc's `tagColors` setting, its local-API version, deletion feed,
/// and effective library version. Never writes to the database.
fn read_tag_colors_state(
    db: &dyn SqlBackend,
    library_id: i64,
) -> CoreResult<(Option<(Value, i64)>, BTreeMap<String, i64>, i64)> {
    let colors = get_tag_colors_for(db, library_id)?;
    let tracked = load_tracked_settings_meta(db, library_id)?;
    let mut deleted = load_deleted_settings(db, library_id)?;
    let lib_ver = library_max_version(db, library_id)?;

    let prev = tracked.get("tagColors").and_then(|entry| {
        let val = entry.get("value")?.clone();
        let ver = entry.get("version").and_then(Value::as_i64)?;
        Some((val, ver))
    });

    if !colors.is_empty() {
        let cur_val = tag_colors_to_api_value(&colors);
        return match prev {
            Some((prev_val, prev_ver))
                if prev_val == cur_val && !deleted.contains_key("tagColors") =>
            {
                Ok((Some((cur_val, prev_ver)), deleted, lib_ver.max(prev_ver)))
            }
            None if !deleted.contains_key("tagColors") && lib_ver > 0 => {
                Ok((Some((cur_val, lib_ver)), deleted, lib_ver))
            }
            _ => {
                let ver = lib_ver + 1;
                deleted.remove("tagColors");
                Ok((Some((cur_val, ver)), deleted, ver))
            }
        };
    }

    if prev.is_some() {
        let del_ver = lib_ver + 1;
        deleted.insert("tagColors".to_owned(), del_ver);
        return Ok((None, deleted, del_ver));
    }
    Ok((None, deleted, lib_ver))
}

fn parse_setting_write_object(key: &str, v: &Value) -> CoreResult<(Value, Option<i64>)> {
    let Some(obj) = v.as_object() else {
        return Err(CoreError::http(
            400,
            format!("Invalid property '{key}'; expected JSON setting object"),
        ));
    };
    for prop in obj.keys() {
        if prop != "value" && prop != "version" {
            return Err(CoreError::http(400, format!("Invalid property '{prop}'")));
        }
    }
    let Some(raw_val) = obj.get("value") else {
        return Err(CoreError::http(400, "'value' property not provided"));
    };
    if raw_val.is_null() {
        return Err(CoreError::http(400, "'value' property not provided"));
    }
    let version = match obj.get("version") {
        None => None,
        Some(Value::Number(n)) => match n.as_i64() {
            Some(ver) if ver >= 0 => Some(ver),
            _ => return Err(CoreError::http(400, "'version' must be an integer")),
        },
        Some(_) => return Err(CoreError::http(400, "'version' must be an integer")),
    };
    let char_len = match raw_val {
        Value::String(s) => s.chars().count(),
        other => serde_json::to_string(other)?.chars().count(),
    };
    if char_len > MAX_SETTING_VALUE_CHARS {
        return Err(CoreError::http(
            400,
            format!("'value' cannot be longer than {MAX_SETTING_VALUE_CHARS} characters"),
        ));
    }
    if key == "tagColors" {
        let Some(arr) = raw_val.as_array() else {
            return Err(CoreError::http(400, "'value' must be an array"));
        };
        if arr.is_empty() {
            return Err(CoreError::http(400, "'value' array cannot be empty"));
        }
        let normalized = normalize_tag_colors(raw_val)?;
        return Ok((tag_colors_to_api_value(&normalized), version));
    }
    Ok((raw_val.clone(), version))
}

fn with_settings_sync_header(mut res: ApiResponse) -> ApiResponse {
    res.headers.insert(
        SETTINGS_SYNC_HEADER.to_owned(),
        SETTINGS_SYNC_LOCAL_ONLY.to_owned(),
    );
    res
}

fn not_modified_response(version: i64) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert("Last-Modified-Version".to_owned(), version.to_string());
    ApiResponse {
        status: 304,
        headers,
        body: Vec::new(),
    }
}

fn parse_since_param(req: &ApiRequest) -> CoreResult<i64> {
    let Some(raw) = req.query.get("since") else {
        return Ok(0);
    };
    let trimmed = raw.trim();
    let val = trimmed
        .parse::<i64>()
        .map_err(|_| CoreError::http(400, format!("Invalid 'since' value '{raw}'")))?;
    if val < 0 {
        return Err(CoreError::http(400, format!("Invalid 'since' value '{raw}'")));
    }
    Ok(val)
}

fn parse_if_modified_since(req: &ApiRequest) -> CoreResult<Option<i64>> {
    let Some(raw) = header(req, "if-modified-since-version") else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let ver = trimmed
        .parse::<i64>()
        .map_err(|_| CoreError::http(400, "Invalid If-Modified-Since-Version header"))?;
    if ver < 0 {
        return Err(CoreError::http(400, "Invalid If-Modified-Since-Version header"));
    }
    Ok(Some(ver))
}

fn handle_deleted(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    let since = parse_since_param(req)?;
    let (_, deleted, lib_ver) = read_tag_colors_state(ctx.db, scope.library_id)?;
    let settings: Vec<&str> = deleted
        .iter()
        .filter(|(_, ver)| **ver > since)
        .map(|(k, _)| k.as_str())
        .collect();
    let mut res = json_response(
        200,
        &json!({
            "collections": [],
            "items": [],
            "searches": [],
            "tags": [],
            "settings": settings
        }),
    );
    res.headers
        .insert("Last-Modified-Version".to_owned(), lib_ver.to_string());
    Ok((res, None))
}

fn handle_settings_list(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    let since = parse_since_param(req)?;
    let imsv = parse_if_modified_since(req)?;
    let (current_tc, _, lib_ver) = read_tag_colors_state(ctx.db, scope.library_id)?;
    if let Some(v) = imsv
        && lib_ver <= v
    {
        return Ok((with_settings_sync_header(not_modified_response(lib_ver)), None));
    }

    let mut out = Map::new();
    if let Some((val, ver)) = current_tc
        && (since == 0 || ver > since)
    {
        out.insert("tagColors".to_owned(), json!({ "value": val, "version": ver }));
    }
    let total = out.len();
    let mut res = with_settings_sync_header(json_response(200, &Value::Object(out)));
    res.headers
        .insert("Last-Modified-Version".to_owned(), lib_ver.to_string());
    Ok((res, Some(total)))
}

fn handle_setting_single(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, Option<usize>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Setting not found"));
    }
    let imsv = parse_if_modified_since(req)?;
    let (current_tc, _, _) = read_tag_colors_state(ctx.db, scope.library_id)?;
    let (val, ver) = match (key, current_tc) {
        ("tagColors", Some(entry)) => entry,
        _ => return Err(CoreError::http(404, "Setting not found")),
    };
    if let Some(v) = imsv
        && ver <= v
    {
        return Ok((with_settings_sync_header(not_modified_response(ver)), None));
    }
    let mut res = with_settings_sync_header(json_response(
        200,
        &json!({ "value": val, "version": ver }),
    ));
    res.headers
        .insert("Last-Modified-Version".to_owned(), ver.to_string());
    Ok((res, None))
}

fn handle_post_settings(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    current_ver: i64,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    let expected = parse_if_unmodified_since(req)?;
    let body = read_json_body(req)?;
    let Some(obj) = body.as_object() else {
        return Err(CoreError::http(400, "Uploaded data must be a JSON object"));
    };
    if obj.len() > MAX_WRITE_SETTINGS {
        return Err(CoreError::http(
            413,
            format!("Cannot add more than {MAX_WRITE_SETTINGS} settings at a time"),
        ));
    }

    let mut parsed: Vec<(&str, Value, Option<i64>)> = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        validate_setting_key_supported(k)?;
        let (val, body_ver) = parse_setting_write_object(k, v)?;
        parsed.push((k.as_str(), val, body_ver));
    }

    let new_ver = in_tx(ctx.db, || {
        let (current_tc, _, lib_ver) = read_tag_colors_state(ctx.db, scope.library_id)?;
        let effective_ver = lib_ver.max(current_ver);
        check_version_precondition(expected, effective_ver)?;

        let mut next_tag_colors: Option<Value> = None;
        for (k, val, body_ver) in parsed {
            if let Some(ver) = body_ver {
                match &current_tc {
                    None if ver > 0 => {
                        return Err(CoreError::http(
                            404,
                            format!("Setting '{k}' doesn't exist (expected version {ver}; use 0 instead)"),
                        ));
                    }
                    Some((_, cur_ver)) if *cur_ver != ver => {
                        return Err(CoreError::http(
                            412,
                            format!(
                                "Setting '{k}' has been modified since specified version (expected {ver}, found {cur_ver})"
                            ),
                        ));
                    }
                    _ => {}
                }
            }
            let changed = current_tc.as_ref().is_none_or(|(cur, _)| *cur != val);
            if changed {
                next_tag_colors = Some(val);
            }
        }

        if let Some(val) = next_tag_colors {
            let (_, ver) = write_tag_colors_in_tx(ctx.db, scope.library_id, &val)?;
            Ok(ver)
        } else {
            Ok(effective_ver)
        }
    })?;

    Ok((
        with_settings_sync_header(no_content()),
        new_ver,
        extract_client_version(req),
    ))
}

fn handle_put_setting(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    if key.trim().is_empty() {
        return Err(CoreError::http(400, "Setting key must not be empty"));
    }
    validate_setting_key_supported(key)?;

    let body = read_json_body(req)?;
    if !body.is_object() {
        return Err(CoreError::http(400, "Uploaded data must be a JSON object"));
    }
    let (val, body_ver) = parse_setting_write_object(key, &body)?;
    let header_ver = parse_if_unmodified_since(req)?;
    if let (Some(hv), Some(bv)) = (header_ver, body_ver)
        && hv != bv
    {
        return Err(CoreError::http(
            400,
            format!(
                "If-Unmodified-Since-Version value does not match JSON 'version' property ({hv} != {bv})"
            ),
        ));
    }

    let new_ver = in_tx(ctx.db, || {
        let (current_tc, _, lib_ver) = read_tag_colors_state(ctx.db, scope.library_id)?;
        if let Some(hv) = header_ver {
            match &current_tc {
                None if hv > 0 => {
                    return Err(CoreError::http(
                        404,
                        format!("Setting '{key}' doesn't exist (expected version {hv}; use 0 instead)"),
                    ));
                }
                Some((_, cur_ver)) if *cur_ver > hv => {
                    return Err(CoreError::http(
                        412,
                        format!(
                            "Setting '{key}' has been modified since specified version (expected {hv}, found {cur_ver})"
                        ),
                    ));
                }
                _ => {}
            }
        }
        if let Some(bv) = body_ver {
            match &current_tc {
                None if bv > 0 => {
                    return Err(CoreError::http(
                        404,
                        format!("Setting '{key}' doesn't exist (expected version {bv}; use 0 instead)"),
                    ));
                }
                Some((_, cur_ver)) if *cur_ver != bv => {
                    return Err(CoreError::http(
                        412,
                        format!(
                            "Setting '{key}' has been modified since specified version (expected {bv}, found {cur_ver})"
                        ),
                    ));
                }
                _ => {}
            }
        }
        if header_ver.is_none() && body_ver.is_none() && current_tc.is_some() {
            return Err(CoreError::http(
                428,
                "Either If-Unmodified-Since-Version or 'version' property must be provided for single-setting writes",
            ));
        }

        let unchanged = current_tc.as_ref().is_some_and(|(cur, _)| *cur == val);
        if unchanged {
            Ok(lib_ver)
        } else {
            let (_, ver) = write_tag_colors_in_tx(ctx.db, scope.library_id, &val)?;
            Ok(ver)
        }
    })?;

    Ok((
        with_settings_sync_header(no_content()),
        new_ver,
        extract_client_version(req),
    ))
}

fn handle_delete_setting(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    key: &str,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Setting not found"));
    }
    validate_setting_key_supported(key)?;
    let expected = parse_if_unmodified_since(req)?;

    let new_ver = in_tx(ctx.db, || {
        let (current_tc, _, _) = read_tag_colors_state(ctx.db, scope.library_id)?;
        let Some((_, existing_ver)) = current_tc else {
            return Err(CoreError::http(404, "Setting not found"));
        };
        check_version_precondition(expected, existing_ver)?;
        let (_, ver) = clear_tag_colors_in_tx(ctx.db, scope.library_id)?;
        Ok(ver)
    })?;
    Ok((
        with_settings_sync_header(no_content()),
        new_ver,
        extract_client_version(req),
    ))
}

fn handle_delete_settings_batch(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    current_ver: i64,
) -> CoreResult<(ApiResponse, i64, Option<String>)> {
    let expected = parse_if_unmodified_since(req)?;
    let raw_keys = req
        .query
        .get("settingKey")
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    if raw_keys.is_empty() {
        return Err(CoreError::http(400, "settingKey parameter not provided"));
    }
    let keys = split_unique_csv(raw_keys);
    if keys.is_empty() {
        return Err(CoreError::http(400, "settingKey parameter not provided"));
    }
    if keys.len() > MAX_DELETE_SETTINGS {
        return Err(CoreError::http(
            400,
            format!("Cannot delete more than {MAX_DELETE_SETTINGS} settings at once"),
        ));
    }
    for key in &keys {
        validate_setting_key_supported(key)?;
    }

    let new_ver = in_tx(ctx.db, || {
        let (current_tc, _, lib_ver) = read_tag_colors_state(ctx.db, scope.library_id)?;
        let effective_ver = lib_ver.max(current_ver);
        check_version_precondition(expected, effective_ver)?;
        if current_tc.is_some() && keys.iter().any(|k| k == "tagColors") {
            let (_, ver) = clear_tag_colors_in_tx(ctx.db, scope.library_id)?;
            Ok(ver)
        } else {
            Ok(effective_ver)
        }
    })?;

    Ok((
        with_settings_sync_header(no_content()),
        new_ver,
        extract_client_version(req),
    ))
}

// -----------------------------------------------------------------------------
// Generic Helpers
// -----------------------------------------------------------------------------

fn with_zotero_headers(
    res: ApiResponse,
    total_results: Option<usize>,
    last_modified_version: Option<i64>,
) -> ApiResponse {
    with_zotero_headers_cv(res, total_results, last_modified_version, None)
}

fn with_zotero_headers_cv(
    mut res: ApiResponse,
    total_results: Option<usize>,
    last_modified_version: Option<i64>,
    client_version: Option<&str>,
) -> ApiResponse {
    res.headers
        .insert("Zotero-API-Version".to_owned(), ZOTERO_API_VERSION.to_owned());
    res.headers
        .insert("X-Zotero-Version".to_owned(), ZOTERO_CLIENT_VERSION.to_owned());
    res.headers.insert(
        "X-Zinc-Client-Version".to_owned(),
        client_version.unwrap_or(ZINC_CLIENT_VERSION).to_owned(),
    );
    if let Some(total) = total_results {
        res.headers
            .insert("Total-Results".to_owned(), total.to_string());
    }
    if let Some(ver) = last_modified_version {
        res.headers
            .entry("Last-Modified-Version".to_owned())
            .or_insert_with(|| ver.to_string());
    }
    res
}

fn err_resp(
    status: u16,
    message: &str,
    total: Option<usize>,
    last_mod: Option<i64>,
) -> ApiResponse {
    with_zotero_headers(json_response(status, &json!({ "error": message })), total, last_mod)
}

fn core_err_resp(err: &CoreError, last_mod: Option<i64>) -> ApiResponse {
    core_err_resp_cv(err, last_mod, None)
}

fn core_err_resp_cv(err: &CoreError, last_mod: Option<i64>, client_version: Option<&str>) -> ApiResponse {
    let res = zn_base::http::error_response(err);
    with_zotero_headers_cv(res, None, last_mod, client_version)
}

fn core_err_status_msg(err: &CoreError) -> (u16, String) {
    match err {
        CoreError::Http { status, message, .. } => (*status, message.clone()),
        CoreError::InvalidInput(msg) => (400, msg.clone()),
        CoreError::Unsupported(msg) => (501, msg.clone()),
        other => (500, other.to_string()),
    }
}

fn meta_version_key(library_id: i64) -> String {
    format!("zotero_api_version:{library_id}")
}

fn library_max_version(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    let meta_key = meta_version_key(library_id);
    let rows = db.query_rows(
        "SELECT COALESCE(MAX(v), 0) AS mv FROM (
            SELECT MAX(version) AS v FROM items WHERE library_id = ?
            UNION ALL
            SELECT MAX(version) AS v FROM collections WHERE library_id = ?
            UNION ALL
            SELECT CAST(value AS INTEGER) AS v FROM meta WHERE name = ?
         )",
        &[
            SqlValue::Integer(library_id),
            SqlValue::Integer(library_id),
            SqlValue::Text(meta_key),
        ],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("mv")).unwrap_or(0))
}

fn next_library_version(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    let next = library_max_version(db, library_id)? + 1;
    let meta_key = meta_version_key(library_id);
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?)
         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(meta_key), SqlValue::Text(next.to_string())],
    )?;
    Ok(next)
}

fn client_version_meta_key(library_id: i64) -> String {
    format!("zotero_client_version:{library_id}")
}

fn sanitize_client_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CLIENT_VERSION_LEN
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn extract_client_version(req: &ApiRequest) -> Option<String> {
    header(req, "x-zinc-client-version")
        .or_else(|| header(req, "zotero-client-version"))
        .and_then(sanitize_client_version)
}

fn persist_client_version(
    db: &dyn SqlBackend,
    library_id: i64,
    client_version: &str,
) -> CoreResult<()> {
    let key = client_version_meta_key(library_id);
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?)
         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(key), SqlValue::Text(client_version.to_owned())],
    )?;
    Ok(())
}

fn load_client_version(db: &dyn SqlBackend, library_id: i64) -> Option<String> {
    let key = client_version_meta_key(library_id);
    db.query_rows(
        "SELECT value FROM meta WHERE name = ?",
        &[SqlValue::Text(key)],
    )
    .ok()
    .and_then(|rows| rows.first().and_then(|r| r.get_str("value")).and_then(sanitize_client_version))
}

fn write_token_meta_key(library_id: i64, token: &str) -> String {
    format!("zotero_write_token:{library_id}:{token}")
}

fn extract_write_token(req: &ApiRequest) -> Option<String> {
    let raw = header(req, "zotero-write-token")?.trim();
    if raw.is_empty()
        || raw.len() > MAX_WRITE_TOKEN_LEN
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    Some(raw.to_owned())
}

fn lookup_write_token(
    db: &dyn SqlBackend,
    library_id: i64,
    token: &str,
    fallback_cv: Option<&str>,
) -> Option<ApiResponse> {
    let key = write_token_meta_key(library_id, token);
    let rows = db
        .query_rows(
            "SELECT value FROM meta WHERE name = ?",
            &[SqlValue::Text(key)],
        )
        .ok()?;
    let raw = rows.first()?.get_str("value")?;
    let val: Value = serde_json::from_str(raw).ok()?;
    let status = val.get("status")?.as_u64()? as u16;
    let body = val
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .as_bytes()
        .to_vec();
    let mut headers = BTreeMap::new();
    if let Some(ct) = val.get("contentType").and_then(Value::as_str) {
        headers.insert("content-type".to_owned(), ct.to_owned());
    }
    headers.insert("Zotero-Write-Token".to_owned(), token.to_owned());
    let last_mod = val.get("lastModifiedVersion").and_then(Value::as_i64);
    let cv = val.get("clientVersion").and_then(Value::as_str).or(fallback_cv);
    Some(with_zotero_headers_cv(
        ApiResponse {
            status,
            headers,
            body,
        },
        None,
        last_mod,
        cv,
    ))
}

fn store_write_token(
    db: &dyn SqlBackend,
    library_id: i64,
    token: &str,
    res: &ApiResponse,
    last_mod: i64,
    client_version: Option<&str>,
) -> CoreResult<()> {
    if !(200..300).contains(&res.status) {
        return Ok(());
    }
    let key = write_token_meta_key(library_id, token);
    let ct = res
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str());
    let body_str = String::from_utf8_lossy(&res.body);
    let record = json!({
        "status": res.status,
        "contentType": ct,
        "body": body_str,
        "lastModifiedVersion": last_mod,
        "clientVersion": client_version,
    });
    let encoded = serde_json::to_string(&record)?;
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?)
         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(key), SqlValue::Text(encoded)],
    )?;
    Ok(())
}

fn parse_if_unmodified_since(req: &ApiRequest) -> CoreResult<Option<i64>> {
    let Some(raw) = header(req, "if-unmodified-since-version") else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let ver = trimmed
        .parse::<i64>()
        .map_err(|_| CoreError::http(400, "Invalid If-Unmodified-Since-Version header"))?;
    if ver < 0 {
        return Err(CoreError::http(400, "Invalid If-Unmodified-Since-Version header"));
    }
    Ok(Some(ver))
}

fn check_version_precondition(expected: Option<i64>, current: i64) -> CoreResult<()> {
    if let Some(exp) = expected
        && current > exp
    {
        return Err(CoreError::http(
            412,
            format!("Precondition failed: current version {current} is newer than {exp}"),
        ));
    }
    Ok(())
}

fn item_row_from_detail(detail: ItemDetail, version: i64) -> ItemRow {
    let mut data = detail.data;
    let key = data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let item_type = data
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let parent_key = data
        .get("parentItem")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let cols = derive_columns(&data);
    data.insert("version".to_owned(), Value::from(version));
    if !data.contains_key("relations") {
        data.insert("relations".to_owned(), Value::Object(Map::new()));
    }
    ItemRow {
        key,
        item_type,
        parent_key,
        title: cols.title,
        creators_summary: cols.creators_summary,
        year: cols.year,
        version,
        data,
    }
}

fn parse_normalized_tags(tags_val: Option<&Value>) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = tags_val.and_then(Value::as_array) {
        for t in arr {
            let (raw_tag, ty) = match t {
                Value::String(s) => (s.as_str(), 0i64),
                Value::Object(o) => (
                    o.get("tag").and_then(Value::as_str).unwrap_or(""),
                    o.get("type").and_then(Value::as_i64).unwrap_or(0),
                ),
                _ => ("", 0),
            };
            let tag = raw_tag.trim();
            if tag.is_empty() || !seen.insert(tag.to_owned()) {
                continue;
            }
            out.push((tag.to_owned(), ty));
        }
    }
    out
}

fn parse_parent_collection_field(
    obj: &Map<String, Value>,
    clear_if_missing: bool,
) -> CoreResult<Option<Option<String>>> {
    let val = obj.get("parentCollection").or_else(|| obj.get("parentKey"));
    match val {
        None => Ok(if clear_if_missing { Some(None) } else { None }),
        Some(Value::Bool(false)) | Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) if s.is_empty() => Ok(Some(None)),
        Some(Value::String(s)) => Ok(Some(Some(s.clone()))),
        Some(_) => Err(CoreError::http(
            400,
            "parentCollection must be a string, false, or null",
        )),
    }
}

fn split_unique_csv(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .map(str::to_owned)
        .collect()
}

fn json_is_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn require_item_in_library(db: &dyn SqlBackend, key: &str, library_id: i64) -> CoreResult<()> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Item not found"));
    }
    let rows = db.query_rows(
        "SELECT 1 FROM items WHERE key = ? AND library_id = ? AND item_type <> 'annotation'",
        &[SqlValue::Text(key.to_owned()), SqlValue::Integer(library_id)],
    )?;
    if rows.is_empty() {
        return Err(CoreError::http(404, "Item not found"));
    }
    Ok(())
}

fn require_collection_in_library(db: &dyn SqlBackend, key: &str, library_id: i64) -> CoreResult<()> {
    if key.is_empty() {
        return Err(CoreError::http(404, "Collection not found"));
    }
    let rows = db.query_rows(
        "SELECT 1 FROM collections WHERE key = ? AND library_id = ?",
        &[SqlValue::Text(key.to_owned()), SqlValue::Integer(library_id)],
    )?;
    if rows.is_empty() {
        return Err(CoreError::http(404, "Collection not found"));
    }
    Ok(())
}

fn parse_pagination(req: &ApiRequest) -> CoreResult<(usize, usize)> {
    let limit = match req.query.get("limit").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| CoreError::http(400, "Invalid limit"))?
            .clamp(1, MAX_LIMIT),
        None => DEFAULT_LIMIT,
    };
    let start = match req.query.get("start").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(raw) => raw
            .parse::<isize>()
            .map_err(|_| CoreError::http(400, "Invalid start"))?
            .max(0) as usize,
        None => 0,
    };
    Ok((start, limit))
}

fn parse_direction(req: &ApiRequest, default: &str) -> CoreResult<&'static str> {
    let raw = req
        .query
        .get("direction")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(default);
    if raw.eq_ignore_ascii_case("asc") {
        Ok("ASC")
    } else if raw.eq_ignore_ascii_case("desc") {
        Ok("DESC")
    } else {
        Err(CoreError::http(400, format!("Invalid direction: {raw}")))
    }
}

fn requested_format(req: &ApiRequest) -> String {
    req.query
        .get("format")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "json".to_owned())
}

fn parse_includes(req: &ApiRequest) -> HashSet<String> {
    req.query
        .get("include")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn request_base_url(req: &ApiRequest) -> String {
    let host = header(req, "host")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1:23119");
    format!("http://{host}")
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn decode_segment(raw: &str) -> String {
    percent_decode_bytes(raw, false)
}

/// Form-encoded (`application/x-www-form-urlencoded`) query value decoding:
/// converts `+` to ASCII space (` `) while preserving `%2B` as literal `+`.
fn decode_query_value(raw: &str) -> String {
    percent_decode_bytes(raw, true)
}

fn parse_query_string(raw_query: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in raw_query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(decode_query_value(k), decode_query_value(v));
    }
    map
}

fn percent_decode_bytes(raw: &str, plus_as_space: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if plus_as_space && bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

pub(crate) fn effective_attachment_base_dir(db_path: Option<&str>) -> Option<String> {
    let f = db_path?;
    let cfg = read_config(Some(f));
    let zb = configured_zotero_data_dir(f, None);
    effective_base_dir(&cfg, zb.as_deref())
}

fn parse_byte_range(range_hdr: &str, size: u64) -> Option<(u64, u64, bool)> {
    let trimmed = range_hdr.trim();
    let rest = trimmed.strip_prefix("bytes=")?;
    let (start_s, end_s) = rest.split_once('-')?;
    if start_s.is_empty() && end_s.is_empty() {
        return None;
    }
    if !start_s.bytes().all(|b| b.is_ascii_digit()) || !end_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if size == 0 || suffix == 0 {
            return Some((0, 0, true));
        }
        let start = size.saturating_sub(suffix);
        return Some((start, size - 1, false));
    }
    let start: u64 = start_s.parse().ok()?;
    let end: u64 = if end_s.is_empty() {
        size.saturating_sub(1)
    } else {
        end_s.parse::<u64>().ok()?.min(size.saturating_sub(1))
    };
    if size == 0 || start >= size || start > end {
        return Some((0, 0, true));
    }
    Some((start, end, false))
}

fn read_file_range(path: &str, start: u64, len: usize) -> CoreResult<Vec<u8>> {
    let mut file = File::open(path)
        .map_err(|e| CoreError::http(503, format!("The file could not be read: {e}")))?;
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .map_err(|e| CoreError::http(503, format!("The file could not be read: {e}")))?;
    }
    let mut buf = vec![0u8; len];
    let mut filled = 0;
    while filled < len {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(CoreError::http(
                    503,
                    format!("The file could not be read: {e}"),
                ))
            }
        }
    }
    buf.truncate(filled);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use zn_connector::connector::handlers::DisabledHttpBackend;
    use zn_db::db::attachments::insert_attachment_row;
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::items::{create_item, patch_item, CreateItemOptions};
    use zn_db::db::libraries::{upsert_group_library, GroupInfo};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::db::tags::set_tag_colors_for;
    use zn_search::search::fts::{rebuild_search_index, search_items, SearchOpts};
    use zn_search::searches::store::{create_saved_search, SystemClock};

    use super::*;

    fn req(method: &str, path: &str, query: &[(&str, &str)]) -> ApiRequest {
        let mut q = BTreeMap::new();
        for (k, v) in query {
            q.insert((*k).to_owned(), (*v).to_owned());
        }
        ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: q,
            headers: BTreeMap::new(),
            body: None,
        }
    }

    fn hdr<'a>(res: &'a ApiResponse, name: &str) -> Option<&'a str> {
        res.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json_body(res: &ApiResponse) -> Value {
        serde_json::from_slice(&res.body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(&res.body)))
    }

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    /// Like [`super::handle`], with what a program that may change the library sends.
    fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest, enabled: bool) -> Option<ApiResponse> {
        let mut req = req.clone();
        if is_write_method(&req.method) {
            let key = ctx.ui_selection.local_api_keys().issue("Test", None, false).unwrap();
            req.headers.insert("zotero-api-key".to_owned(), key);
            req.headers.insert("zotero-server-id".to_owned(), server_id(ctx.db, ctx.ui_selection).unwrap());
        }
        super::handle(ctx, &req, enabled)
    }

    fn seed_db() -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        create_collection(
            &db,
            "Neuroscience",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLL0001".into()),
            },
        )
        .unwrap();
        create_collection(
            &db,
            "Subfield",
            Some("COLL0001"),
            None,
            CreateCollectionOptions {
                key: Some("COLL0002".into()),
            },
        )
        .unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Neural Scaling Laws",
                "creators": [
                    { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }
                ],
                "date": "2023-06-15",
                "publicationTitle": "Nature Computation",
                "DOI": "10.1000/nsl",
                "tags": [{ "tag": "ml" }, { "tag": "scaling" }],
                "collections": ["COLL0001"]
            })),
            None,
            CreateItemOptions {
                key: Some("ITEM0001".into()),
                now_iso: Some("2024-03-01T00:00:00Z".into()),
            },
        )
        .unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "note",
                "note": "<p>Important insight</p>",
                "parentItem": "ITEM0001"
            })),
            None,
            CreateItemOptions {
                key: Some("NOTE0001".into()),
                now_iso: Some("2024-03-02T00:00:00Z".into()),
            },
        )
        .unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "attachment",
                "title": "paper.pdf",
                "contentType": "application/pdf",
                "linkMode": "imported_file",
                "parentItem": "ITEM0001"
            })),
            None,
            CreateItemOptions {
                key: Some("ATT00001".into()),
                now_iso: Some("2024-03-03T00:00:00Z".into()),
            },
        )
        .unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "book",
                "title": "Systems Biology",
                "creators": [
                    { "creatorType": "author", "firstName": "Alan", "lastName": "Turing" }
                ],
                "date": "2020",
                "tags": [{ "tag": "ml" }]
            })),
            None,
            CreateItemOptions {
                key: Some("ITEM0002".into()),
                now_iso: Some("2024-02-01T00:00:00Z".into()),
            },
        )
        .unwrap();

        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Trashed Paper"
            })),
            None,
            CreateItemOptions {
                key: Some("TRSH0001".into()),
                now_iso: Some("2024-01-01T00:00:00Z".into()),
            },
        )
        .unwrap();
        patch_item(&db, "TRSH0001", &obj(json!({ "deleted": 1 }))).unwrap();

        // Set explicit versions so `format=versions` and `Last-Modified-Version` are non-zero.
        db.execute(
            "UPDATE items SET version = 7 WHERE key = 'ITEM0001'",
            &[],
        )
        .unwrap();
        db.execute(
            "UPDATE items SET version = 5 WHERE key = 'ITEM0002'",
            &[],
        )
        .unwrap();

        db
    }

    fn with_ctx(db: &RusqliteBackend, f: impl FnOnce(&RouteCtx<'_>)) {
        let ui_selection = Arc::new(UiSelectionState::new());
        let http = DisabledHttpBackend;
        let ctx = RouteCtx {
            db,
            db_path: None,
            ui_selection: &ui_selection,
            http: &http,
        };
        f(&ctx);
    }

    #[test]
    fn disabled_non_get_and_non_matching_paths() {
        let db = seed_db();
        with_ctx(&db, |ctx| {
            // Non-matching paths return None regardless of enabled flag.
            assert!(handle(ctx, &req("GET", "/api/items", &[]), true).is_none());
            assert!(handle(ctx, &req("GET", "/api/items", &[]), false).is_none());
            assert!(handle(ctx, &req("GET", "/api/libraries", &[]), true).is_none());

            // Disabled returns 403 text/plain with Zotero headers.
            let disabled = handle(ctx, &req("GET", "/api/users/0/items", &[]), false).unwrap();
            assert_eq!(disabled.status, 403);
            assert_eq!(
                String::from_utf8_lossy(&disabled.body),
                "Local API is not enabled"
            );
            assert_eq!(hdr(&disabled, "X-Zotero-Version"), Some("10.0.0"));
            assert_eq!(hdr(&disabled, "Zotero-API-Version"), Some("3"));

            let disabled_groups = handle(ctx, &req("GET", "/api/groups", &[]), false).unwrap();
            assert_eq!(disabled_groups.status, 403);
            assert_eq!(hdr(&disabled_groups, "X-Zotero-Version"), Some("10.0.0"));
            assert_eq!(hdr(&disabled_groups, "Zotero-API-Version"), Some("3"));

            // Unsupported HTTP method returns 405; write methods on read-only routes return 405.
            let trace = handle(ctx, &req("TRACE", "/api/users/0/items", &[]), true).unwrap();
            assert_eq!(trace.status, 405);
            assert_eq!(json_body(&trace)["error"], json!("Method not allowed"));
            assert_eq!(hdr(&trace, "X-Zotero-Version"), Some("10.0.0"));
            assert_eq!(hdr(&trace, "Zotero-API-Version"), Some("3"));

            let ro_post = handle(ctx, &req("POST", "/api/users/0/items/top", &[]), true).unwrap();
            assert_eq!(ro_post.status, 405);
            assert_eq!(hdr(&ro_post, "Zotero-API-Version"), Some("3"));

            // HEAD returns same headers with empty body.
            let head = handle(ctx, &req("HEAD", "/api/users/0/items/top", &[]), true).unwrap();
            assert_eq!(head.status, 200);
            assert!(head.body.is_empty());
            assert_eq!(hdr(&head, "Total-Results"), Some("2"));
            assert_eq!(hdr(&head, "X-Zotero-Version"), Some("10.0.0"));
            assert_eq!(hdr(&head, "Zotero-API-Version"), Some("3"));
            assert_eq!(hdr(&head, "Last-Modified-Version"), Some("7"));
        });
    }

    #[test]
    fn items_top_single_children_and_trash() {
        let db = seed_db();
        with_ctx(&db, |ctx| {
            // /items returns all 4 non-deleted items (2 top-level + note + attachment)
            let all = handle(ctx, &req("GET", "/api/users/0/items", &[]), true).unwrap();
            assert_eq!(all.status, 200);
            assert_eq!(hdr(&all, "Total-Results"), Some("4"));
            assert_eq!(hdr(&all, "Last-Modified-Version"), Some("7"));
            assert_eq!(hdr(&all, "X-Zotero-Version"), Some("10.0.0"));
            assert_eq!(hdr(&all, "Zotero-API-Version"), Some("3"));
            assert_eq!(json_body(&all).as_array().unwrap().len(), 4);

            // Any numeric uid maps to local user library
            let uid_alias = handle(ctx, &req("GET", "/api/users/42/items/top", &[]), true).unwrap();
            assert_eq!(uid_alias.status, 200);
            assert_eq!(hdr(&uid_alias, "Total-Results"), Some("2"));

            // /items/top returns 2 top-level items
            let top = handle(ctx, &req("GET", "/api/users/0/items/top", &[]), true).unwrap();
            assert_eq!(top.status, 200);
            assert_eq!(hdr(&top, "Total-Results"), Some("2"));
            let top_arr = json_body(&top);
            let top_keys: Vec<&str> = top_arr
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["key"].as_str().unwrap())
                .collect();
            assert!(top_keys.contains(&"ITEM0001"));
            assert!(top_keys.contains(&"ITEM0002"));
            assert!(!top_keys.contains(&"NOTE0001"));

            // /items/:key single envelope
            let one = handle(ctx, &req("GET", "/api/users/0/items/ITEM0001", &[]), true).unwrap();
            assert_eq!(one.status, 200);
            let one_j = json_body(&one);
            assert_eq!(one_j["key"], json!("ITEM0001"));
            assert_eq!(one_j["version"], json!(7));
            assert_eq!(one_j["library"]["type"], json!("user"));
            assert_eq!(one_j["library"]["id"], json!(0));
            assert_eq!(one_j["meta"]["numChildren"], json!(2));
            assert_eq!(one_j["data"]["title"], json!("Neural Scaling Laws"));

            let missing = handle(ctx, &req("GET", "/api/users/0/items/NOPE0000", &[]), true).unwrap();
            assert_eq!(missing.status, 404);

            // /items/:key/children
            let kids = handle(
                ctx,
                &req("GET", "/api/users/0/items/ITEM0001/children", &[]),
                true,
            )
            .unwrap();
            assert_eq!(kids.status, 200);
            assert_eq!(hdr(&kids, "Total-Results"), Some("2"));
            let kids_json = json_body(&kids);
            let kids_keys: Vec<&str> = kids_json
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["key"].as_str().unwrap())
                .collect();
            assert!(kids_keys.contains(&"NOTE0001"));
            assert!(kids_keys.contains(&"ATT00001"));

            // /items/trash
            let trash = handle(ctx, &req("GET", "/api/users/0/items/trash", &[]), true).unwrap();
            assert_eq!(trash.status, 200);
            assert_eq!(hdr(&trash, "Total-Results"), Some("1"));
            let trash_arr = json_body(&trash);
            assert_eq!(trash_arr[0]["key"], json!("TRSH0001"));
        });
    }

    #[test]
    fn collections_tags_searches_and_misc() {
        let db = seed_db();
        create_saved_search(
            &db,
            &json!({
                "key": "SRCH0001",
                "name": "ML Papers",
                "conditions": [{ "field": "tag", "operator": "is", "value": "ml" }],
                "options": { "match": "all" }
            }),
            &SystemClock,
        )
        .unwrap();

        with_ctx(&db, |ctx| {
            let colls = handle(ctx, &req("GET", "/api/users/0/collections", &[]), true).unwrap();
            assert_eq!(colls.status, 200);
            assert_eq!(hdr(&colls, "Total-Results"), Some("2"));

            let top_colls =
                handle(ctx, &req("GET", "/api/users/0/collections/top", &[]), true).unwrap();
            assert_eq!(top_colls.status, 200);
            assert_eq!(hdr(&top_colls, "Total-Results"), Some("1"));
            let tc_j = json_body(&top_colls);
            assert_eq!(tc_j[0]["key"], json!("COLL0001"));
            assert_eq!(tc_j[0]["data"]["parentCollection"], json!(false));
            assert_eq!(tc_j[0]["meta"]["numCollections"], json!(1));
            assert_eq!(tc_j[0]["meta"]["numItems"], json!(1));

            let sub_colls = handle(
                ctx,
                &req("GET", "/api/users/0/collections/COLL0001/collections", &[]),
                true,
            )
            .unwrap();
            assert_eq!(sub_colls.status, 200);
            assert_eq!(json_body(&sub_colls)[0]["key"], json!("COLL0002"));
            assert_eq!(
                json_body(&sub_colls)[0]["data"]["parentCollection"],
                json!("COLL0001")
            );

            let coll_items = handle(
                ctx,
                &req("GET", "/api/users/0/collections/COLL0001/items", &[]),
                true,
            )
            .unwrap();
            assert_eq!(coll_items.status, 200);
            assert_eq!(hdr(&coll_items, "Total-Results"), Some("1"));
            assert_eq!(json_body(&coll_items)[0]["key"], json!("ITEM0001"));

            let tags = handle(ctx, &req("GET", "/api/users/0/tags", &[]), true).unwrap();
            assert_eq!(tags.status, 200);
            assert_eq!(hdr(&tags, "Total-Results"), Some("2"));
            let tags_j = json_body(&tags);
            assert_eq!(tags_j[0]["tag"], json!("ml"));
            assert_eq!(tags_j[0]["meta"]["type"], json!(0));
            assert_eq!(tags_j[0]["meta"]["numItems"], json!(2));
            assert_eq!(tags_j[1]["tag"], json!("scaling"));
            assert_eq!(tags_j[1]["meta"]["numItems"], json!(1));

            let searches = handle(ctx, &req("GET", "/api/users/0/searches", &[]), true).unwrap();
            assert_eq!(searches.status, 200);
            assert_eq!(hdr(&searches, "Total-Results"), Some("1"));
            assert_eq!(json_body(&searches)[0]["key"], json!("SRCH0001"));

            let deleted = handle(ctx, &req("GET", "/api/users/0/deleted", &[]), true).unwrap();
            assert_eq!(deleted.status, 200);
            assert_eq!(
                json_body(&deleted),
                json!({ "collections": [], "items": [], "searches": [], "tags": [], "settings": [] })
            );

            let settings = handle(ctx, &req("GET", "/api/users/0/settings", &[]), true).unwrap();
            assert_eq!(settings.status, 200);
            assert_eq!(json_body(&settings), json!({}));

            let pubs = handle(
                ctx,
                &req("GET", "/api/users/0/publications/items", &[]),
                true,
            )
            .unwrap();
            assert_eq!(pubs.status, 200);
            assert_eq!(json_body(&pubs), json!([]));
        });
    }

    #[test]
    fn filters_pagination_and_export_formats() {
        let db = seed_db();
        with_ctx(&db, |ctx| {
            // itemType=-attachment excludes ATT00001 (leaves 3 items)
            let no_att = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items",
                    &[("itemType", "-attachment")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(no_att.status, 200);
            assert_eq!(hdr(&no_att, "Total-Results"), Some("3"));

            // itemType=-attachment || note excludes both attachment and note (leaves 2 items)
            let no_att_note = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items",
                    &[("itemType", "-attachment || note")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&no_att_note, "Total-Results"), Some("2"));

            // q=...
            let searched = handle(
                ctx,
                &req("GET", "/api/users/0/items", &[("q", "Turing")]),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&searched, "Total-Results"), Some("1"));
            assert_eq!(json_body(&searched)[0]["key"], json!("ITEM0002"));

            // itemKey=K1,K2
            let by_keys = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items",
                    &[("itemKey", "ITEM0001,ITEM0002")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&by_keys, "Total-Results"), Some("2"));

            // limit & start with Total-Results reflecting pre-pagination count
            let paged = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/top",
                    &[("sort", "title"), ("direction", "asc"), ("limit", "1"), ("start", "1")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&paged, "Total-Results"), Some("2"));
            let paged_j = json_body(&paged);
            assert_eq!(paged_j.as_array().unwrap().len(), 1);
            assert_eq!(paged_j[0]["key"], json!("ITEM0002")); // "Systems Biology" after "Neural Scaling Laws"

            // format=keys
            let keys_res = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/top",
                    &[("format", "keys"), ("sort", "title"), ("direction", "asc")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(keys_res.status, 200);
            assert_eq!(String::from_utf8_lossy(&keys_res.body), "ITEM0001\nITEM0002");

            // format=versions
            let vers_res = handle(
                ctx,
                &req("GET", "/api/users/0/items/top", &[("format", "versions")]),
                true,
            )
            .unwrap();
            assert_eq!(vers_res.status, 200);
            assert_eq!(
                json_body(&vers_res),
                json!({ "ITEM0001": 7, "ITEM0002": 5 })
            );

            // format=csljson
            let csl_res = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/top",
                    &[("format", "csljson"), ("sort", "title"), ("direction", "asc")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(csl_res.status, 200);
            let csl_j = json_body(&csl_res);
            let csl_items = csl_j["items"].as_array().unwrap();
            assert_eq!(csl_items.len(), 2);
            assert_eq!(csl_items[0]["id"], json!("ITEM0001"));
            assert_eq!(csl_items[0]["type"], json!("article-journal"));

            // format=bibtex
            let bib_res = handle(
                ctx,
                &req("GET", "/api/users/0/items/top", &[("format", "bibtex")]),
                true,
            )
            .unwrap();
            assert_eq!(bib_res.status, 200);
            let bib_txt = String::from_utf8_lossy(&bib_res.body);
            assert!(bib_txt.contains("@article{"), "got: {bib_txt}");
            assert!(bib_txt.contains("@book{"), "got: {bib_txt}");
            assert!(bib_txt.contains("Lovelace"), "got: {bib_txt}");

            // tag positive & negative filter
            let tag_pos = handle(
                ctx,
                &req("GET", "/api/users/0/items/top", &[("tag", "scaling")]),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&tag_pos, "Total-Results"), Some("1"));
            assert_eq!(json_body(&tag_pos)[0]["key"], json!("ITEM0001"));

            let tag_neg = handle(
                ctx,
                &req("GET", "/api/users/0/items/top", &[("tag", "-scaling")]),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&tag_neg, "Total-Results"), Some("1"));
            assert_eq!(json_body(&tag_neg)[0]["key"], json!("ITEM0002"));

            // /items/:key/tags
            let item_tags = handle(
                ctx,
                &req("GET", "/api/users/0/items/ITEM0001/tags", &[]),
                true,
            )
            .unwrap();
            assert_eq!(item_tags.status, 200);
            assert_eq!(hdr(&item_tags, "Total-Results"), Some("2"));

            // include=csljson
            let inc_csl = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/ITEM0001",
                    &[("include", "csljson")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(inc_csl.status, 200);
            let inc_j = json_body(&inc_csl);
            assert_eq!(inc_j["csljson"]["type"], json!("article-journal"));
            assert_eq!(inc_j["data"]["title"], json!("Neural Scaling Laws"));
        });
    }

    #[test]
    fn group_libraries_file_and_fulltext() {
        let db = seed_db();
        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 999,
                name: "Shared Lab".into(),
                editable: true,
                files_editable: true,
                version: 3,
            },
        )
        .unwrap();
        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Group Discovery"
            })),
            Some(g.id),
            CreateItemOptions {
                key: Some("GRP00001".into()),
                now_iso: Some("2024-05-01T00:00:00Z".into()),
            },
        )
        .unwrap();

        // Write a temp PDF file and attach it to ATTFILE1, plus fulltext row.
        let tmp_pdf = std::env::temp_dir().join(format!("zn-local-api-{}.pdf", std::process::id()));
        std::fs::write(&tmp_pdf, b"%PDF-1.4\nhello").unwrap();
        create_item(
            &db,
            &obj(json!({
                "itemType": "attachment",
                "title": "doc.pdf",
                "contentType": "application/pdf",
                "linkMode": "linked_file"
            })),
            None,
            CreateItemOptions {
                key: Some("ATTFILE1".into()),
                now_iso: None,
            },
        )
        .unwrap();
        db.execute("DELETE FROM attachments WHERE item_key = 'ATTFILE1'", &[])
            .unwrap();
        insert_attachment_row(
            &db,
            "ATTFILE1",
            "linked_file",
            Some("application/pdf"),
            Some(&tmp_pdf.to_string_lossy()),
            None,
        )
        .unwrap();
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
             VALUES('ATTFILE1', 'Extracted PDF text', 'document-worker', '2024-05-01T00:00:00Z')",
            &[],
        )
        .unwrap();

        with_ctx(&db, |ctx| {
            let groups = handle(ctx, &req("GET", "/api/groups", &[]), true).unwrap();
            assert_eq!(groups.status, 200);
            let gj = json_body(&groups);
            assert_eq!(gj[0]["id"], json!(999));
            assert_eq!(gj[0]["data"]["name"], json!("Shared Lab"));
            assert_eq!(gj[0]["meta"]["numItems"], json!(1));

            let ugroups = handle(ctx, &req("GET", "/api/users/0/groups", &[]), true).unwrap();
            assert_eq!(ugroups.status, 200);
            assert_eq!(json_body(&ugroups), gj);

            let grp_items =
                handle(ctx, &req("GET", "/api/groups/999/items/top", &[]), true).unwrap();
            assert_eq!(grp_items.status, 200);
            assert_eq!(json_body(&grp_items)[0]["key"], json!("GRP00001"));

            let missing_grp =
                handle(ctx, &req("GET", "/api/groups/12345/items", &[]), true).unwrap();
            assert_eq!(missing_grp.status, 404);

            let file_res =
                handle(ctx, &req("GET", "/api/users/0/items/ATTFILE1/file", &[]), true).unwrap();
            assert_eq!(file_res.status, 200);
            assert_eq!(file_res.body, b"%PDF-1.4\nhello");
            assert_eq!(hdr(&file_res, "content-type"), Some("application/pdf"));

            let ft_res = handle(
                ctx,
                &req("GET", "/api/users/0/items/ATTFILE1/fulltext", &[]),
                true,
            )
            .unwrap();
            assert_eq!(ft_res.status, 200);
            let ft_j = json_body(&ft_res);
            assert_eq!(ft_j["content"], json!("Extracted PDF text"));
            assert_eq!(ft_j["indexedChars"], json!(18));
            assert_eq!(ft_j["totalChars"], json!(18));

            let no_ft = handle(
                ctx,
                &req("GET", "/api/users/0/items/ATT00001/fulltext", &[]),
                true,
            )
            .unwrap();
            assert_eq!(no_ft.status, 404);
        });

        let _ = std::fs::remove_file(&tmp_pdf);
    }

    fn req_with(
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> ApiRequest {
        let mut r = req(method, path, query);
        for (k, v) in headers {
            r.headers.insert((*k).to_owned(), (*v).to_owned());
        }
        if let Some(b) = body {
            r.headers
                .entry("Content-Type".to_owned())
                .or_insert_with(|| "application/json".to_owned());
            r.body = Some(serde_json::to_vec(b).unwrap());
        }
        r
    }

    #[test]
    fn full_text_search_follows_every_write() {
        let db = seed_db();
        rebuild_search_index(&db).unwrap();
        let found = |word: &str| -> Vec<String> {
            let hits = search_items(&db, word, SearchOpts::default()).unwrap().hits;
            hits.into_iter().map(|hit| hit.key).collect()
        };
        let none: [&str; 0] = [];
        with_ctx(&db, |ctx| {
            let send = |method: &str, path: &str, query: &[(&str, &str)], body: Option<Value>| {
                let req = req_with(method, path, query, &[], body.as_ref());
                let res = handle(ctx, &req, true).unwrap();
                assert!(res.status < 300, "{method} {path}: {}", String::from_utf8_lossy(&res.body));
            };
            let new = json!([
                { "key": "NEWBOOK1", "itemType": "book", "title": "Quokka" },
                { "key": "NEWNOTE1", "itemType": "note", "parentItem": "NEWBOOK1", "note": "<p>numbat</p>" }
            ]);
            send("POST", "/api/users/0/items", &[], Some(new));
            assert_eq!(found("quokka"), ["NEWBOOK1"]);
            assert_eq!(found("numbat"), ["NEWBOOK1"], "a note is found with its item");

            send("PATCH", "/api/users/0/items/NEWBOOK1", &[], Some(json!({ "title": "Bilby" })));
            assert_eq!(found("bilby"), ["NEWBOOK1"]);
            assert_eq!(found("quokka"), none, "the old title is gone");

            let put = json!({ "itemType": "book", "title": "Wombat", "tags": [{ "tag": "marsupial" }] });
            send("PUT", "/api/users/0/items/NEWBOOK1", &[], Some(put));
            assert_eq!(found("wombat marsupial"), ["NEWBOOK1"]);
            assert_eq!(found("bilby"), none);

            send("DELETE", "/api/users/0/tags", &[("tag", "marsupial")], None);
            assert_eq!(found("marsupial"), none);

            send("DELETE", "/api/users/0/items/NEWNOTE1", &[], None);
            assert_eq!(found("numbat"), none, "a note in the trash");
            send("PATCH", "/api/users/0/items/NEWNOTE1", &[], Some(json!({ "deleted": 0 })));
            assert_eq!(found("numbat"), ["NEWBOOK1"], "and back");
            send("DELETE", "/api/users/0/items", &[("itemKey", "NEWNOTE1")], None);
            assert_eq!(found("numbat"), none);
        });
    }

    #[test]
    fn write_items_batch_put_patch_delete_and_concurrency() {
        let db = seed_db();
        with_ctx(&db, |ctx| {
            // POST batch with one valid client-supplied key, one auto key, and one invalid key.
            let payload = json!([
                {
                    "key": "CUSTOM01",
                    "itemType": "journalArticle",
                    "title": "Deep Learning Survey",
                    "abstractNote": "Initial abstract",
                    "DOI": "10.1000/dls"
                },
                {
                    "itemType": "book",
                    "title": "Auto Key Book"
                },
                {
                    "key": "bad!",
                    "itemType": "book",
                    "title": "Should Fail"
                }
            ]);
            let post_res = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/items",
                    &[],
                    &[
                        ("Zotero-API-Version", "3"),
                        ("Zotero-Write-Token", "tok-items-1"),
                        ("Zotero-Client-Version", "10.0.4"),
                    ],
                    Some(&payload),
                ),
                true,
            )
            .unwrap();
            assert_eq!(post_res.status, 200);
            assert_eq!(hdr(&post_res, "Last-Modified-Version"), Some("8"));
            assert_eq!(hdr(&post_res, "Zotero-Write-Token"), Some("tok-items-1"));
            assert_eq!(hdr(&post_res, "X-Zinc-Client-Version"), Some("10.0.4"));
            let post_j = json_body(&post_res);
            assert_eq!(post_j["successful"]["0"]["key"], json!("CUSTOM01"));
            assert_eq!(post_j["successful"]["0"]["version"], json!(8));
            assert_eq!(post_j["success"]["0"], json!("CUSTOM01"));
            assert_eq!(post_j["success"]["1"], post_j["successful"]["1"]["key"]);
            assert!(post_j["success"].get("2").is_none());
            assert!(post_j["successful"]["1"]["key"].is_string());
            assert_eq!(post_j["failed"]["2"]["code"], json!(400));
            assert_eq!(post_j["unchanged"], json!({}));

            // Idempotent replay with same Zotero-Write-Token returns exact cached response.
            let replay = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/items",
                    &[],
                    &[("Zotero-Write-Token", "tok-items-1")],
                    Some(&payload),
                ),
                true,
            )
            .unwrap();
            assert_eq!(replay.status, 200);
            assert_eq!(json_body(&replay), post_j);
            assert_eq!(hdr(&replay, "Last-Modified-Version"), Some("8"));

            // Duplicate key fails per-index without failing valid sibling.
            let dup = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/items",
                    &[],
                    &[],
                    Some(&json!([{ "key": "CUSTOM01", "itemType": "book", "title": "Dup" }])),
                ),
                true,
            )
            .unwrap();
            assert_eq!(dup.status, 200);
            assert_eq!(json_body(&dup)["failed"]["0"]["code"], json!(409));

            // PATCH with stale If-Unmodified-Since-Version -> 412.
            let stale_patch = handle(
                ctx,
                &req_with(
                    "PATCH",
                    "/api/users/0/items/CUSTOM01",
                    &[],
                    &[("If-Unmodified-Since-Version", "7")],
                    Some(&json!({ "title": "Stale" })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale_patch.status, 412);

            // PATCH with matching version -> 204 and merges fields.
            let ok_patch = handle(
                ctx,
                &req_with(
                    "PATCH",
                    "/api/users/0/items/CUSTOM01",
                    &[],
                    &[("If-Unmodified-Since-Version", "8")],
                    Some(&json!({ "title": "Updated Deep Learning" })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_patch.status, 204);
            assert_eq!(hdr(&ok_patch, "Last-Modified-Version"), Some("9"));
            let after_patch =
                json_body(&handle(ctx, &req("GET", "/api/users/0/items/CUSTOM01", &[]), true).unwrap());
            assert_eq!(after_patch["data"]["title"], json!("Updated Deep Learning"));
            assert_eq!(after_patch["data"]["abstractNote"], json!("Initial abstract"));
            assert_eq!(after_patch["version"], json!(9));

            // PUT replaces item completely (omitted abstractNote/DOI cleared).
            let ok_put = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/items/CUSTOM01",
                    &[],
                    &[("If-Unmodified-Since-Version", "9")],
                    Some(&json!({ "itemType": "journalArticle", "title": "Replaced Title" })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_put.status, 204);
            assert_eq!(hdr(&ok_put, "Last-Modified-Version"), Some("10"));
            let after_put =
                json_body(&handle(ctx, &req("GET", "/api/users/0/items/CUSTOM01", &[]), true).unwrap());
            assert_eq!(after_put["data"]["title"], json!("Replaced Title"));
            assert!(after_put["data"].get("abstractNote").is_none());
            assert!(after_put["data"].get("DOI").is_none());

            // DELETE single with stale version -> 412, then valid -> 204.
            let stale_del = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/items/CUSTOM01",
                    &[],
                    &[("If-Unmodified-Since-Version", "9")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale_del.status, 412);
            let ok_del = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/items/CUSTOM01",
                    &[],
                    &[("If-Unmodified-Since-Version", "10")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_del.status, 204);
            let trash = json_body(&handle(ctx, &req("GET", "/api/users/0/items/trash", &[]), true).unwrap());
            assert!(trash.as_array().unwrap().iter().any(|x| x["key"] == json!("CUSTOM01")));

            // Batch DELETE ?itemKey=ITEM0001,ITEM0002 -> 204.
            let batch_del = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/items",
                    &[("itemKey", "ITEM0001,ITEM0002")],
                    &[],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(batch_del.status, 204);
            let remaining = json_body(&handle(ctx, &req("GET", "/api/users/0/items/top", &[]), true).unwrap());
            assert_eq!(remaining.as_array().unwrap().len(), 1); // only auto-key book remains
        });
    }

    #[test]
    fn write_collections_and_delete_tags() {
        let db = seed_db();
        with_ctx(&db, |ctx| {
            let create_res = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/collections",
                    &[],
                    &[],
                    Some(&json!([
                        { "key": "NEWCOL01", "name": "Reading List" },
                        { "key": "NEWCOL02", "name": "Child List", "parentCollection": "NEWCOL01" },
                        { "key": "bad", "name": "Invalid Key" }
                    ])),
                ),
                true,
            )
            .unwrap();
            assert_eq!(create_res.status, 200);
            let cj = json_body(&create_res);
            assert_eq!(cj["successful"]["0"]["key"], json!("NEWCOL01"));
            assert_eq!(cj["success"]["0"], json!("NEWCOL01"));
            assert_eq!(cj["successful"]["1"]["data"]["parentCollection"], json!("NEWCOL01"));
            assert_eq!(cj["failed"]["2"]["code"], json!(400));

            let patch_res = handle(
                ctx,
                &req_with(
                    "PATCH",
                    "/api/users/0/collections/NEWCOL02",
                    &[],
                    &[("If-Unmodified-Since-Version", "8")],
                    Some(&json!({ "name": "Renamed Child", "parentCollection": false })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(patch_res.status, 204);
            let got = json_body(&handle(ctx, &req("GET", "/api/users/0/collections/NEWCOL02", &[]), true).unwrap());
            assert_eq!(got["data"]["name"], json!("Renamed Child"));
            assert_eq!(got["data"]["parentCollection"], json!(false));

            let stale = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/collections/NEWCOL02",
                    &[],
                    &[("If-Unmodified-Since-Version", "8")],
                    Some(&json!({ "name": "Should Fail" })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale.status, 412);

            let del_batch = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/collections",
                    &[("collectionKey", "NEWCOL01,NEWCOL02")],
                    &[],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(del_batch.status, 204);
            assert_eq!(
                handle(ctx, &req("GET", "/api/users/0/collections/NEWCOL01", &[]), true)
                    .unwrap()
                    .status,
                404
            );

            // DELETE tags removes tag from all items in the library.
            let del_tag = handle(
                ctx,
                &req_with("DELETE", "/api/users/0/tags", &[("tag", "ml")], &[], None),
                true,
            )
            .unwrap();
            assert_eq!(del_tag.status, 204);
            let tags_after = json_body(&handle(ctx, &req("GET", "/api/users/0/tags", &[]), true).unwrap());
            let tag_names: Vec<&str> = tags_after
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["tag"].as_str().unwrap())
                .collect();
            assert!(!tag_names.contains(&"ml"));
            assert!(tag_names.contains(&"scaling"));
        });
    }

    #[test]
    fn settings_round_trip_and_group_isolation() {
        let db = seed_db();
        let rw_group = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 301,
                name: "Lab Writable".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let _ro_group = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 302,
                name: "Lab Read Only".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();

        with_ctx(&db, |ctx| {
            // Unknown setting -> 400; valid Zotero setting Zinc does not own -> 501 (never fake 204).
            let unknown_put = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/theme",
                    &[],
                    &[],
                    Some(&json!({ "value": "dark" })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(unknown_put.status, 400);

            let unsupported_post = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/settings",
                    &[],
                    &[],
                    Some(&json!({
                        "feeds": { "value": { "abc": {} } }
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(unsupported_post.status, 501);

            let unsupported_put = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/autoRenameFiles",
                    &[],
                    &[],
                    Some(&json!({ "value": true })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(unsupported_put.status, 501);

            // Empty tagColors array rejected (use DELETE to clear).
            let empty_tc = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[],
                    Some(&json!({ "value": [] })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(empty_tc.status, 400);

            // POST tagColors with non-zero version when absent -> 404.
            let missing_ver = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/settings",
                    &[],
                    &[],
                    Some(&json!({
                        "tagColors": {
                            "value": [{ "name": "ml", "color": "#FF6666" }],
                            "version": 5
                        }
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(missing_ver.status, 404);

            // POST tagColors (version 0 for creation) writes through to zn-db's real tagColors owner.
            let post_s = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/settings",
                    &[],
                    &[],
                    Some(&json!({
                        "tagColors": {
                            "value": [{ "name": "ml", "color": "#FF6666" }],
                            "version": 0
                        }
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(post_s.status, 204);
            assert_eq!(hdr(&post_s, "Last-Modified-Version"), Some("8"));
            assert_eq!(hdr(&post_s, SETTINGS_SYNC_HEADER), Some(SETTINGS_SYNC_LOCAL_ONLY));
            let db_colors = get_tag_colors_for(&db, USER_LIBRARY).unwrap();
            assert_eq!(db_colors.len(), 1);
            assert_eq!(db_colors[0].name, "ml");
            assert_eq!(db_colors[0].color, "#FF6666");

            // GET all, GET single, ?since filter, and If-Modified-Since-Version -> 304.
            let all_res = handle(ctx, &req("GET", "/api/users/0/settings", &[]), true).unwrap();
            assert_eq!(all_res.status, 200);
            assert_eq!(hdr(&all_res, "Total-Results"), Some("1"));
            assert_eq!(hdr(&all_res, SETTINGS_SYNC_HEADER), Some(SETTINGS_SYNC_LOCAL_ONLY));
            assert_eq!(
                json_body(&all_res)["tagColors"],
                json!({ "value": [{ "name": "ml", "color": "#FF6666" }], "version": 8 })
            );

            let since_before = handle(
                ctx,
                &req("GET", "/api/users/0/settings", &[("since", "7")]),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&since_before, "Total-Results"), Some("1"));
            assert!(json_body(&since_before).get("tagColors").is_some());

            let since_at = handle(
                ctx,
                &req("GET", "/api/users/0/settings", &[("since", "8")]),
                true,
            )
            .unwrap();
            assert_eq!(hdr(&since_at, "Total-Results"), Some("0"));
            assert_eq!(json_body(&since_at), json!({}));

            let not_mod = handle(
                ctx,
                &req_with(
                    "GET",
                    "/api/users/0/settings",
                    &[],
                    &[("If-Modified-Since-Version", "8")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(not_mod.status, 304);

            let one_s = json_body(
                &handle(ctx, &req("GET", "/api/users/0/settings/tagColors", &[]), true).unwrap(),
            );
            assert_eq!(
                one_s,
                json!({ "value": [{ "name": "ml", "color": "#FF6666" }], "version": 8 })
            );

            // PUT existing setting without header or body version -> 428.
            let missing_precond = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[],
                    Some(&json!({ "value": [{ "name": "ml", "color": "#2ea8e5" }] })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(missing_precond.status, 428);

            // PUT mismatched header & body versions -> 400.
            let mismatch_put = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[("If-Unmodified-Since-Version", "8")],
                    Some(&json!({
                        "value": [{ "name": "ml", "color": "#2ea8e5" }],
                        "version": 7
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(mismatch_put.status, 400);

            // PUT stale header -> 412; stale body version -> 412.
            let stale_hdr = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[("If-Unmodified-Since-Version", "7")],
                    Some(&json!({ "value": [{ "name": "ml", "color": "#2ea8e5" }] })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale_hdr.status, 412);

            let stale_body = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[],
                    Some(&json!({
                        "value": [{ "name": "ml", "color": "#2ea8e5" }],
                        "version": 7
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale_body.status, 412);

            // Matching future header + body version when cur_ver is lower must still fail with 412.
            let future_both = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[("If-Unmodified-Since-Version", "99")],
                    Some(&json!({
                        "value": [{ "name": "ml", "color": "#2ea8e5" }],
                        "version": 99
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(future_both.status, 412);
            assert_eq!(hdr(&future_both, "Last-Modified-Version"), Some("8"));

            // PUT with matching body version (no header) -> 204 and updates zn-db.
            let ok_body_put = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[],
                    Some(&json!({
                        "value": [{ "name": "ml", "color": "#2ea8e5" }],
                        "version": 8
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_body_put.status, 204);
            assert_eq!(hdr(&ok_body_put, "Last-Modified-Version"), Some("9"));
            assert_eq!(get_tag_colors_for(&db, USER_LIBRARY).unwrap()[0].color, "#2ea8e5");

            // Bulk POST with stale per-setting version -> 412; matching version -> 204.
            let stale_bulk = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/settings",
                    &[],
                    &[],
                    Some(&json!({
                        "tagColors": {
                            "value": [{ "name": "scaling", "color": "#5fb236" }],
                            "version": 8
                        }
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale_bulk.status, 412);

            let ok_bulk = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/settings",
                    &[],
                    &[],
                    Some(&json!({
                        "tagColors": {
                            "value": [{ "name": "scaling", "color": "#5fb236" }],
                            "version": 9
                        }
                    })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_bulk.status, 204);
            assert_eq!(hdr(&ok_bulk, "Last-Modified-Version"), Some("10"));

            // Edit tagColors directly in zn-db (other direction) -> visible via GET /settings?since=10.
            set_tag_colors_for(
                &db,
                USER_LIBRARY,
                &json!([{ "name": "ui-tag", "color": "#a28ae5" }]),
            )
            .unwrap();
            let from_ui = handle(
                ctx,
                &req("GET", "/api/users/0/settings", &[("since", "10")]),
                true,
            )
            .unwrap();
            assert_eq!(from_ui.status, 200);
            assert_eq!(
                json_body(&from_ui)["tagColors"],
                json!({ "value": [{ "name": "ui-tag", "color": "#a28ae5" }], "version": 11 })
            );

            // DELETE stale -> 412, matching -> 204, clears zn-db, appears in /deleted?since=...
            let stale_del = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[("If-Unmodified-Since-Version", "10")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale_del.status, 412);

            let del_s = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[("If-Unmodified-Since-Version", "11")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(del_s.status, 204);
            assert_eq!(hdr(&del_s, "Last-Modified-Version"), Some("12"));
            assert!(get_tag_colors_for(&db, USER_LIBRARY).unwrap().is_empty());
            assert_eq!(
                handle(ctx, &req("GET", "/api/users/0/settings/tagColors", &[]), true)
                    .unwrap()
                    .status,
                404
            );

            let del_feed = json_body(
                &handle(ctx, &req("GET", "/api/users/0/deleted", &[("since", "11")]), true)
                    .unwrap(),
            );
            assert_eq!(del_feed["settings"], json!(["tagColors"]));
            let del_feed_after = json_body(
                &handle(ctx, &req("GET", "/api/users/0/deleted", &[("since", "12")]), true)
                    .unwrap(),
            );
            assert_eq!(del_feed_after["settings"], json!([]));

            // Re-creating tagColors via zn-db after deletion at v12 bumps to v13 so ?since=12 and
            // If-Modified-Since-Version: 12 both see it, and clearing via zn-db bumps to v14 so
            // 404 reports Last-Modified-Version: 14 without GET mutating meta.
            set_tag_colors_for(
                &db,
                USER_LIBRARY,
                &json!([{ "name": "reborn", "color": "#44aa88" }]),
            )
            .unwrap();
            let reborn_since = handle(
                ctx,
                &req("GET", "/api/users/0/settings", &[("since", "12")]),
                true,
            )
            .unwrap();
            assert_eq!(reborn_since.status, 200);
            assert_eq!(
                json_body(&reborn_since)["tagColors"],
                json!({ "value": [{ "name": "reborn", "color": "#44aa88" }], "version": 13 })
            );
            let reborn_imsv = handle(
                ctx,
                &req_with(
                    "GET",
                    "/api/users/0/settings",
                    &[],
                    &[("If-Modified-Since-Version", "12")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(reborn_imsv.status, 200);
            assert_eq!(hdr(&reborn_imsv, "Last-Modified-Version"), Some("13"));

            set_tag_colors_for(&db, USER_LIBRARY, &json!([])).unwrap();
            let after_ui_clear = handle(
                ctx,
                &req("GET", "/api/users/0/settings/tagColors", &[]),
                true,
            )
            .unwrap();
            assert_eq!(after_ui_clear.status, 404);
            assert_eq!(hdr(&after_ui_clear, "Last-Modified-Version"), Some("14"));
            let del_after_ui_clear = json_body(
                &handle(ctx, &req("GET", "/api/users/0/deleted", &[("since", "13")]), true)
                    .unwrap(),
            );
            assert_eq!(del_after_ui_clear["settings"], json!(["tagColors"]));

            // Bulk DELETE /settings?settingKey=tagColors (re-create first) + auth check + stale check.
            let recreate = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/users/0/settings/tagColors",
                    &[],
                    &[],
                    Some(&json!({ "value": [{ "name": "again", "color": "#112233" }] })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(recreate.status, 204);
            let ver_after_recreate = hdr(&recreate, "Last-Modified-Version").unwrap().to_owned();

            // Without Zotero-Server-ID / API key, bulk DELETE is refused (428 / 401).
            let no_sid = super::handle(
                ctx,
                &req("DELETE", "/api/users/0/settings", &[("settingKey", "tagColors")]),
                true,
            )
            .unwrap();
            assert_eq!(no_sid.status, 428);

            let sid = server_id(ctx.db, ctx.ui_selection).unwrap();
            let no_key = super::handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/settings",
                    &[("settingKey", "tagColors")],
                    &[("Zotero-Server-ID", &sid)],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(no_key.status, 401);

            let stale_bulk_del = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/settings",
                    &[("settingKey", "tagColors")],
                    &[("If-Unmodified-Since-Version", "1")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(stale_bulk_del.status, 412);

            let ok_bulk_del = handle(
                ctx,
                &req_with(
                    "DELETE",
                    "/api/users/0/settings",
                    &[("settingKey", "tagColors")],
                    &[("If-Unmodified-Since-Version", &ver_after_recreate)],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_bulk_del.status, 204);
            assert!(get_tag_colors_for(&db, USER_LIBRARY).unwrap().is_empty());

            // Writable group has isolated tagColors; read-only group refuses every setting write with 403.
            let g_put = handle(
                ctx,
                &req_with(
                    "PUT",
                    "/api/groups/301/settings/tagColors",
                    &[],
                    &[],
                    Some(&json!({ "value": [{ "name": "lab", "color": "#ff8800" }] })),
                ),
                true,
            )
            .unwrap();
            assert_eq!(g_put.status, 204);
            assert_eq!(get_tag_colors_for(&db, rw_group.id).unwrap()[0].name, "lab");
            assert!(get_tag_colors_for(&db, USER_LIBRARY).unwrap().is_empty());

            for (method, path, query, body) in [
                (
                    "POST",
                    "/api/groups/302/settings",
                    &[][..],
                    Some(json!({ "tagColors": { "value": [{ "name": "x", "color": "#000000" }] } })),
                ),
                (
                    "PUT",
                    "/api/groups/302/settings/tagColors",
                    &[][..],
                    Some(json!({ "value": [{ "name": "x", "color": "#000000" }] })),
                ),
                ("DELETE", "/api/groups/302/settings/tagColors", &[][..], None),
                (
                    "DELETE",
                    "/api/groups/302/settings",
                    &[("settingKey", "tagColors")][..],
                    None,
                ),
            ] {
                let res = handle(
                    ctx,
                    &req_with(method, path, query, &[], body.as_ref()),
                    true,
                )
                .unwrap();
                assert_eq!(res.status, 403, "{method} {path}");
            }

            // GET /settings and GET /deleted on a read-only group must not mutate `meta`.
            let meta_before = db
                .query_rows("SELECT name, value FROM meta ORDER BY name", &[])
                .unwrap();
            let ro_settings = handle(ctx, &req("GET", "/api/groups/302/settings", &[]), true).unwrap();
            assert_eq!(ro_settings.status, 200);
            let ro_deleted = handle(ctx, &req("GET", "/api/groups/302/deleted", &[]), true).unwrap();
            assert_eq!(ro_deleted.status, 200);
            let meta_after = db
                .query_rows("SELECT name, value FROM meta ORDER BY name", &[])
                .unwrap();
            assert_eq!(meta_before.len(), meta_after.len());
            for (a, b) in meta_before.iter().zip(meta_after.iter()) {
                assert_eq!(a.get_str("name"), b.get_str("name"));
                assert_eq!(a.get_str("value"), b.get_str("value"));
            }
        });
    }

    #[test]
    fn bib_and_citation_reject_missing_or_unusable_styles_instead_of_returning_blank() {
        let db = seed_db();
        with_ctx(&db, |ctx| {
            // Single item with missing style -> 400 (never 200 with empty bib/citation).
            let single_bad = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/ITEM0001",
                    &[("include", "bib,citation"), ("style", "does-not-exist-style")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(single_bad.status, 400);
            assert!(
                json_body(&single_bad)["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("does-not-exist-style")
            );

            // List of items with missing style -> 400 (also for single items inside a list).
            let list_bad = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/top",
                    &[("include", "bib"), ("style", "does-not-exist-style")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(list_bad.status, 400);

            // Empty list or note-only item with missing style -> still 400.
            let empty_bad = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items",
                    &[
                        ("tag", "no-item-has-this-tag"),
                        ("include", "bib"),
                        ("style", "does-not-exist-style"),
                    ],
                ),
                true,
            )
            .unwrap();
            assert_eq!(empty_bad.status, 400);

            let note_bad = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/NOTE0001",
                    &[("include", "citation"), ("style", "does-not-exist-style")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(note_bad.status, 400);

            // format=bib with missing style or raw XML injection -> 400.
            let fmt_bad = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/top",
                    &[("format", "bib"), ("style", "does-not-exist-style")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(fmt_bad.status, 400);

            let raw_xml = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/ITEM0001",
                    &[("format", "bib"), ("style", "<style/>")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(raw_xml.status, 400);

            // Valid style (by slug and by Zotero URI) succeeds with non-empty HTML.
            let ok_uri = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/ITEM0001",
                    &[
                        ("include", "bib,citation"),
                        ("style", "http://www.zotero.org/styles/apa"),
                    ],
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_uri.status, 200);
            let ok_j = json_body(&ok_uri);
            assert!(!ok_j["bib"].as_str().unwrap_or("").trim().is_empty());
            assert!(!ok_j["citation"].as_str().unwrap_or("").trim().is_empty());

            let ok_fmt = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/top",
                    &[("format", "bib"), ("style", "apa")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(ok_fmt.status, 200);
            let html = String::from_utf8_lossy(&ok_fmt.body);
            assert!(html.contains("Lovelace"), "got: {html}");

            // Note-only style without `<bibliography>` falls back to formatted citation list (never blank),
            // both for a single item and for multi-item `format=bib`.
            let note_style = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/ITEM0001",
                    &[("include", "bib"), ("style", "bluebook-law-review")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(note_style.status, 200);
            assert!(!json_body(&note_style)["bib"].as_str().unwrap_or("").trim().is_empty());

            let note_style_list = handle(
                ctx,
                &req(
                    "GET",
                    "/api/users/0/items/top",
                    &[("format", "bib"), ("style", "bluebook-law-review")],
                ),
                true,
            )
            .unwrap();
            assert_eq!(note_style_list.status, 200);
            let note_html = String::from_utf8_lossy(&note_style_list.body);
            assert!(note_html.contains("<ol>"), "got: {note_html}");
            assert!(note_html.contains("<li>"), "got: {note_html}");
        });
    }

    #[test]
    fn form_encoded_plus_decoding_and_csrf_and_client_version() {
        assert_eq!(decode_query_value("deep+learning"), "deep learning");
        assert_eq!(decode_query_value("C%2B%2B"), "C++");
        assert_eq!(decode_query_value("a+b%2Bc%20d"), "a b+c d");
        assert_eq!(decode_segment("C+plus%2B"), "C+plus+");

        let db = seed_db();
        create_item(
            &db,
            &obj(json!({
                "itemType": "journalArticle",
                "title": "Deep Learning in C++",
                "creators": [
                    { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" },
                    { "creatorType": "author", "firstName": "Carl", "lastName": "Miller" }
                ]
            })),
            None,
            CreateItemOptions {
                key: Some("PLUS0001".into()),
                now_iso: Some("2024-04-01T00:00:00Z".into()),
            },
        )
        .unwrap();

        with_ctx(&db, |ctx| {
            // Raw query string in path: `?q=deep+learning` matches space, `?q=C%2B%2B` matches literal `++`.
            let plus_space = handle(
                ctx,
                &req("GET", "/api/users/0/items?q=deep+learning", &[]),
                true,
            )
            .unwrap();
            assert_eq!(plus_space.status, 200);
            assert_eq!(hdr(&plus_space, "Total-Results"), Some("1"));
            assert_eq!(json_body(&plus_space)[0]["key"], json!("PLUS0001"));

            let pct_plus = handle(
                ctx,
                &req("GET", "/api/users/0/items?q=C%2B%2B", &[]),
                true,
            )
            .unwrap();
            assert_eq!(pct_plus.status, 200);
            assert_eq!(hdr(&pct_plus, "Total-Results"), Some("1"));
            assert_eq!(json_body(&pct_plus)[0]["key"], json!("PLUS0001"));

            // Every author is found, and words in quotation marks stay together.
            for (q, found) in [
                ("miller", "1"),
                ("%22carl+miller%22+deep", "1"),
                ("%22ann+miller%22", "0"),
                ("%22deep+learning%22", "1"),
                ("learning+deep", "1"),
                ("%22learning+deep%22", "0"),
            ] {
                for qmode in ["titleCreatorYear", "everything"] {
                    let path = format!("/api/users/0/items?q={q}&qmode={qmode}");
                    let answer = handle(ctx, &req("GET", &path, &[]), true).unwrap();
                    assert_eq!(hdr(&answer, "Total-Results"), Some(found), "{path}");
                }
            }

            // Cross-origin CSRF write rejected with 403.
            let csrf = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/items",
                    &[],
                    &[("Origin", "https://evil.example")],
                    Some(&json!([{ "itemType": "book", "title": "Evil" }])),
                ),
                true,
            )
            .unwrap();
            assert_eq!(csrf.status, 403);

            // Localhost and extension origins are allowed.
            let ext_ok = handle(
                ctx,
                &req_with(
                    "POST",
                    "/api/users/0/items",
                    &[],
                    &[
                        ("Origin", "chrome-extension://abcdefghijklmnop"),
                        ("X-Zinc-Client-Version", "2.1.0"),
                    ],
                    Some(&json!([{ "itemType": "book", "title": "From Ext" }])),
                ),
                true,
            )
            .unwrap();
            assert_eq!(ext_ok.status, 200);
            assert_eq!(hdr(&ext_ok, "X-Zinc-Client-Version"), Some("2.1.0"));

            // Persisted clientVersion is exposed on subsequent GET responses too.
            let get_after = handle(ctx, &req("GET", "/api/users/0/items/top", &[]), true).unwrap();
            assert_eq!(get_after.status, 200);
            assert_eq!(hdr(&get_after, "X-Zinc-Client-Version"), Some("2.1.0"));
            assert_eq!(hdr(&get_after, "Zotero-API-Version"), Some("3"));

            // An unknown Zotero-API-Version is refused as in Zotero.
            let bad_ver = handle(
                ctx,
                &req_with(
                    "GET",
                    "/api/users/0/items",
                    &[],
                    &[("Zotero-API-Version", "2")],
                    None,
                ),
                true,
            )
            .unwrap();
            assert_eq!(bad_ver.status, 501);
        });
    }
}
