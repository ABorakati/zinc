//! Zotero 10 read-only Local Web API v3 (`/api/users/:uid/*` and `/api/groups*`).
//!
//! Serves external Zotero integrations (Obsidian Zotero Integration / ZotLit, `pyzotero(local=True)`,
//! Raycast/Alfred, Pandoc/LaTeX scripts, third-party Zotero MCP servers) talking to Zinc's local
//! HTTP server on port 23119 using Zotero Web API v3 envelopes, headers, filtering, pagination,
//! and export formats.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::{json, Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::{header, json_response, text_response};
use zn_base::schema::canonical_field;
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_bbt::export_bibtex::{item_to_csl, BbtExportItem, BibOptions};
use zn_bbt::types::BbtExportFormat;
use zn_cite_runtime::CiteOutputFormat;
use zn_db::db::attachments::get_attachment_with_base;
use zn_db::db::collections::{list_collections, Collection};
use zn_db::db::libraries::{
    get_library, library_by_group_id, list_libraries, Library, LibraryType, USER_LIBRARY,
};
use zn_db::files::storage::{
    configured_zotero_data_dir, effective_base_dir, guess_content_type, read_config,
};
use zn_search::searches::store::{get_saved_search, list_saved_searches};
use zn_search::searches::types::SavedSearch;
use zn_zport::bbt_rpc::export_better_format;

use super::RouteCtx;

const ZOTERO_API_VERSION: &str = "3";
const ZOTERO_CLIENT_VERSION: &str = "10.0.0";
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;
const MAX_QUICK_TERMS: usize = 16;
const LIKE_ESCAPE: &str = "ESCAPE '\\'";
const ANY_SKIP: &str = "('key', 'itemType', 'parentItem', 'dateAdded', 'dateModified', 'version', 'linkMode', 'contentType', 'md5', 'mtime')";

/// Dispatches Zotero Local Web API v3 read-only requests (`/api/users/...` and `/api/groups...`).
///
/// Returns `None` for any path outside `/api/users/...` and `/api/groups` / `/api/groups/...`.
pub(crate) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest, enabled: bool) -> Option<ApiResponse> {
    if !matches_local_api_path(&req.path) {
        return None;
    }

    if !enabled {
        let res = text_response(403, "text/plain; charset=utf-8", "Local API is not enabled");
        return Some(with_zotero_headers(res, None, Some(0)));
    }

    let method = req.method.to_ascii_uppercase();
    if method != "GET" && method != "HEAD" {
        let res = json_response(405, &json!({ "error": "Local API is read-only" }));
        return Some(with_zotero_headers(res, None, Some(0)));
    }

    let mut res = dispatch(ctx, req);
    if method == "HEAD" {
        res.body.clear();
    }
    Some(res)
}

fn matches_local_api_path(path: &str) -> bool {
    path.starts_with("/api/users/") || path == "/api/groups" || path.starts_with("/api/groups/")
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

fn dispatch(ctx: &RouteCtx<'_>, req: &ApiRequest) -> ApiResponse {
    let trimmed = req.path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();

    match parts.as_slice() {
        ["api", "groups"] => handle_groups_list(ctx, req),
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
            dispatch_scope(ctx, req, &scope, rest)
        }
        ["api", "users", uid_raw, "groups"] => {
            let uid_str = decode_segment(uid_raw);
            if !is_digits(&uid_str) {
                return err_resp(404, "User not found", None, Some(0));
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
            dispatch_scope(ctx, req, &scope, rest)
        }
        _ => err_resp(404, "Not found", None, Some(0)),
    }
}

fn dispatch_scope(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    rest: &[&str],
) -> ApiResponse {
    let last_mod = library_max_version(ctx.db, scope.library_id).unwrap_or(0);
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
        ["deleted"] => Ok((
            json_response(
                200,
                &json!({
                    "collections": [],
                    "items": [],
                    "searches": [],
                    "tags": [],
                    "settings": []
                }),
            ),
            None,
        )),
        ["settings"] => Ok((json_response(200, &json!({})), None)),
        ["publications", "items"] => handle_publications_items(req),
        _ => Err(CoreError::http(404, "Not found")),
    };

    match result {
        Ok((res, total)) => with_zotero_headers(res, total, Some(last_mod)),
        Err(e) => core_err_resp(&e, Some(last_mod)),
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
        apply_search_filter(q_raw, qmode, &mut where_parts, &mut params)?;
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
        "json" => {
            let includes = parse_includes(req);
            let base_url = request_base_url(req);
            let ctx_maps = load_item_envelope_context(ctx, &mut items)?;
            let envelopes: Vec<Value> = items
                .into_iter()
                .map(|it| build_item_envelope(ctx, req, scope, &base_url, it, &ctx_maps, &includes))
                .collect();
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
        "json" => {
            let includes = parse_includes(req);
            let base_url = request_base_url(req);
            let mut items = vec![item];
            let ctx_maps = load_item_envelope_context(ctx, &mut items)?;
            let it = items.into_iter().next().expect("single item");
            let env = build_item_envelope(ctx, req, scope, &base_url, it, &ctx_maps, &includes);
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

fn build_item_envelope(
    ctx: &RouteCtx<'_>,
    req: &ApiRequest,
    scope: &LibraryScope,
    base_url: &str,
    it: ItemRow,
    maps: &EnvelopeContextMaps,
    includes: &HashSet<String>,
) -> Value {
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
    if want_citation || want_bib {
        let style = req
            .query
            .get("style")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("apa");
        let rt = ctx.ui_selection.cite_runtime();
        let engine = rt.document_engine();
        let (cit, bib) = if matches!(it.item_type.as_str(), "note" | "attachment" | "annotation") {
            (String::new(), String::new())
        } else {
            match rt.format_items(engine, style, std::slice::from_ref(&data_val), CiteOutputFormat::Html) {
                Ok(formatted) => (formatted.citation, formatted.bibliography),
                Err(_) => (String::new(), String::new()),
            }
        };
        if want_citation {
            env.insert("citation".to_owned(), Value::String(cit));
        }
        if want_bib {
            env.insert("bib".to_owned(), Value::String(bib));
        }
    }

    env.insert("data".to_owned(), data_val);

    Value::Object(env)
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
    where_parts: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
) -> CoreResult<()> {
    match qmode {
        "titleCreatorYear" => {
            for term in q.split_whitespace().take(MAX_QUICK_TERMS) {
                let like = SqlValue::Text(format!("%{}%", like_escape(term)));
                where_parts.push(format!(
                    "(i.title LIKE ? {LIKE_ESCAPE}
                      OR i.creators_summary LIKE ? {LIKE_ESCAPE}
                      OR CAST(i.year AS TEXT) LIKE ? {LIKE_ESCAPE}
                      OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? {LIKE_ESCAPE}))"
                ));
                for _ in 0..4 {
                    params.push(like.clone());
                }
            }
            Ok(())
        }
        "everything" | "fields" => {
            let everything = qmode == "everything";
            for term in q
                .split(|c: char| c.is_whitespace() || c == '\u{FEFF}')
                .filter(|s| !s.is_empty())
                .take(MAX_QUICK_TERMS)
            {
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
// Generic Helpers
// -----------------------------------------------------------------------------

fn with_zotero_headers(
    mut res: ApiResponse,
    total_results: Option<usize>,
    last_modified_version: Option<i64>,
) -> ApiResponse {
    res.headers
        .insert("Zotero-API-Version".to_owned(), ZOTERO_API_VERSION.to_owned());
    res.headers
        .insert("X-Zotero-Version".to_owned(), ZOTERO_CLIENT_VERSION.to_owned());
    if let Some(total) = total_results {
        res.headers
            .insert("Total-Results".to_owned(), total.to_string());
    }
    if let Some(ver) = last_modified_version {
        res.headers
            .insert("Last-Modified-Version".to_owned(), ver.to_string());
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
    let res = zn_base::http::error_response(err);
    with_zotero_headers(res, None, last_mod)
}

fn library_max_version(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    let rows = db.query_rows(
        "SELECT COALESCE(MAX(v), 0) AS mv FROM (
            SELECT MAX(version) AS v FROM items WHERE library_id = ?
            UNION ALL
            SELECT MAX(version) AS v FROM collections WHERE library_id = ?
         )",
        &[SqlValue::Integer(library_id), SqlValue::Integer(library_id)],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("mv")).unwrap_or(0))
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
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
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

fn effective_attachment_base_dir(db_path: Option<&str>) -> Option<String> {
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
    use zn_search::searches::store::{create_saved_search, SystemClock};

    use super::*;
    use crate::connector_server::UiSelectionState;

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

            // Non-GET/HEAD returns 405 read-only JSON.
            for method in ["POST", "PUT", "PATCH", "DELETE"] {
                let r = handle(ctx, &req(method, "/api/users/0/items", &[]), true).unwrap();
                assert_eq!(r.status, 405);
                assert_eq!(json_body(&r)["error"], json!("Local API is read-only"));
                assert_eq!(hdr(&r, "X-Zotero-Version"), Some("10.0.0"));
                assert_eq!(hdr(&r, "Zotero-API-Version"), Some("3"));
            }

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
}
