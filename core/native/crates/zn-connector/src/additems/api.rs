//! Add-Items HTTP routes (`/api/add/*`) and attachment file/link/reparent helpers.
//!
//! Mirrors `core/src/additems/{api,files}.ts` over `SqlBackend`, `HttpBackend`, and `FsBackend`.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::additems::identifiers::find_arxiv_id;
use crate::additems::sources::{
    add_by_identifier, add_by_url, create_parent, inspect_pdf_attachment, inspect_pdf_bytes_hints,
    retrieve_metadata, validate_fetch_url, AddByUrlRequest, AddByUrlResult, CreateParentRequest,
    RetrieveOptions,
};
use crate::references::ids::item_doi;
use zn_db::db::attachments::insert_attachment_row;
use zn_db::db::collections::collection_exists;
use zn_db::db::items::{
    create_item, get_item_detail, get_item_detail_fs, CreateItemOptions, ItemDetail,
};
use zn_db::db::keys::{derive_columns, generate_key, in_tx, resolve_now_iso};
use zn_db::db::libraries::{
    assert_files_writable, assert_item_writable, assert_writable, library_of_collection,
    library_of_item, resolve_library_str, USER_LIBRARY,
};

fn clear_file_cache() {
    #[cfg(not(target_arch = "wasm32"))]
    zn_db::db::attachments::clear_file_cache();
}

fn resolve_library_value(db: &dyn SqlBackend, v: &Value) -> CoreResult<i64> {
    if let Some(s) = v.as_str() {
        return resolve_library_str(db, Some(s));
    }
    if let Some(n) = v.as_i64() {
        return resolve_library_str(db, Some(&n.to_string()));
    }
    Err(CoreError::http(400, "invalid library"))
}
use zn_db::db::tags::add_tags;
use zn_base::error::{CoreError, CoreResult};
use zn_db::files::replace::decode_base64;
use zn_db::files::storage::{
    copy_verified_with, own_storage_dir, storage_target_for_with, storage_view_with,
    stored_form_for_new_link, FilesConfig, StorageView, TargetRequest,
};
use zn_base::http::{error_response, header, json_response};
use crate::references::sources::{
    crossref_work, encode_uri_component, get_json, http_get_bytes, mailto_for, NetOptions,
};
use zn_search::search::fts::index_item;
use zn_base::traits::{FsBackend, HttpBackend, SqlBackend, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_base::util::os_open::is_absolute as os_is_absolute;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::join_path;

// -----------------------------------------------------------------------------
// Environment & file helpers (files.ts)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct AddFileEnv {
    pub db_file: Option<String>,
    pub base_dir: Option<String>,
    pub own_storage_dir: Option<String>,
    pub managed_dir: Option<String>,
    pub storage_view: Option<StorageView>,
    pub files_config: Option<FilesConfig>,
    pub zotero_base: Option<String>,
    pub now_iso: Option<String>,
}

impl AddFileEnv {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn native(db_file: Option<&str>) -> Self {
        let cfg = zn_db::files::storage::read_config(db_file);
        let zotero_base = db_file.and_then(|f| {
            zn_db::files::storage::db_file_of(Some(f))
                .and_then(|df| zn_db::files::storage::configured_zotero_data_dir(df, None))
        });
        let base_dir = zn_db::files::storage::effective_base_dir(&cfg, zotero_base.as_deref());
        let sv = storage_view_with(&cfg, db_file, None);
        let own = own_storage_dir(db_file);
        let managed = sv.dir.clone();
        Self {
            db_file: db_file.map(str::to_owned),
            base_dir,
            own_storage_dir: own,
            managed_dir: managed,
            storage_view: Some(sv),
            files_config: Some(cfg),
            zotero_base,
            now_iso: None,
        }
    }
}

pub fn storage_root(db_file: Option<&str>) -> String {
    if let Some(own) = own_storage_dir(db_file) {
        return own;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        join_path(
            &std::env::temp_dir().to_string_lossy(),
            &["zotero-next-fulltext", "storage"],
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        "zotero-next-fulltext/storage".to_owned()
    }
}

fn extname(s: &str) -> &str {
    let base = s.rsplit(['/', '\\']).next().unwrap_or(s);
    match base.rfind('.') {
        Some(i) if i > 0 => &base[i..],
        _ => "",
    }
}

fn path_basename(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

pub fn guess_content_type(name: &str) -> &'static str {
    match extname(name).to_ascii_lowercase().as_str() {
        ".pdf" => "application/pdf",
        ".epub" => "application/epub+zip",
        ".html" | ".htm" => "text/html",
        ".txt" => "text/plain",
        ".md" => "text/markdown",
        ".csv" => "text/csv",
        ".json" => "application/json",
        ".xml" => "text/xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".svg" => "image/svg+xml",
        ".doc" => "application/msword",
        ".docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ".xls" => "application/vnd.ms-excel",
        ".xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ".ppt" => "application/vnd.ms-powerpoint",
        ".pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ".zip" => "application/zip",
        ".mp4" => "video/mp4",
        ".mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn is_reserved_device_name(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

pub fn safe_file_name(s: &str) -> String {
    let mut stripped = String::with_capacity(s.len());
    for c in s.chars() {
        if (c as u32) <= 0x1f
            || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        {
            continue;
        }
        stripped.push(c);
    }
    let mut collapsed = String::with_capacity(stripped.len());
    let mut in_ws = true;
    for c in stripped.chars() {
        if c.is_whitespace() {
            if !in_ws {
                collapsed.push(' ');
                in_ws = true;
            }
        } else {
            collapsed.push(c);
            in_ws = false;
        }
    }
    let cleaned = collapsed
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        return "file".to_owned();
    }
    let safe = if is_reserved_device_name(cleaned) {
        format!("_{cleaned}")
    } else {
        cleaned.to_owned()
    };
    let char_count = safe.chars().count();
    if char_count <= 120 {
        return safe;
    }
    let ext = extname(&safe);
    let ext_chars = ext.chars().count();
    let keep = 120usize.saturating_sub(ext_chars);
    let head: String = safe.chars().take(keep).collect();
    format!("{head}{ext}")
}

fn is_abs_portable(path: &str) -> bool {
    if path.contains('\0') {
        return false;
    }
    if os_is_absolute("win32", path) || os_is_absolute("linux", path) {
        return true;
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            return true;
        }
        if rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")) {
            return rest
                .chars()
                .nth(4)
                .is_some_and(|first| first != '\\' && first != '/' && first != '?');
        }
    }
    false
}

fn check_parent(db: &dyn SqlBackend, parent_key: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT parent_key, item_type, deleted FROM items WHERE key = ?",
        &[SqlValue::Text(parent_key.to_owned())],
    )?;
    let Some(p) = rows.first() else {
        return Err(CoreError::http(404, "parent item not found"));
    };
    if p.get_i64("deleted").unwrap_or(0) != 0 {
        return Err(CoreError::http(
            400,
            "cannot attach to an item in the Trash",
        ));
    }
    let it = p.get_str("item_type").unwrap_or("");
    if p.get_str("parent_key").is_some_and(|s| !s.is_empty())
        || it == "attachment"
        || it == "note"
    {
        return Err(CoreError::http(
            400,
            "parent item must be a regular top-level item",
        ));
    }
    Ok(())
}

fn check_collection(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    if !collection_exists(db, key)? {
        return Err(CoreError::http(404, format!("collection not found: {key}")));
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddFileRequest {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub data_base64: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub parent_key: Option<String>,
    #[serde(default)]
    pub collection_key: Option<String>,
    #[serde(default)]
    pub library_id: Option<i64>,
    #[serde(default)]
    pub force_storage: Option<bool>,
    #[serde(default)]
    pub keep_name: Option<bool>,
}

/// Whether [`add_file_with`] can store the file at `path` below the item `parent_key`, without changing anything.
pub fn check_new_file(db: &dyn SqlBackend, parent_key: &str, path: &str) -> CoreResult<()> {
    check_parent(db, parent_key)?;
    let lib = library_of_item(db, parent_key)?.unwrap_or(USER_LIBRARY);
    assert_writable(db, lib)?;
    assert_files_writable(db, lib)?;
    if !is_abs_portable(path) {
        return Err(CoreError::http(400, "path must be an absolute path"));
    }
    Ok(())
}

pub fn add_file_with(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    req: &AddFileRequest,
    bytes: Option<&[u8]>,
    env: &AddFileEnv,
) -> CoreResult<ItemDetail> {
    let mode = req.mode.as_deref().unwrap_or("imported_file");
    if mode != "imported_file" && mode != "linked_file" {
        return Err(CoreError::http(
            400,
            "mode must be imported_file or linked_file",
        ));
    }
    let parent_key = req.parent_key.as_deref().filter(|s| !s.is_empty());
    if let Some(pk) = parent_key {
        check_parent(db, pk)?;
    }
    let collection_key = if parent_key.is_some() {
        None
    } else {
        req.collection_key.as_deref().filter(|s| !s.is_empty())
    };
    if let Some(ck) = collection_key {
        check_collection(db, ck)?;
    }

    let lib = if let Some(pk) = parent_key {
        library_of_item(db, pk)?.unwrap_or(USER_LIBRARY)
    } else if let Some(ck) = collection_key {
        library_of_collection(db, ck)?.unwrap_or(USER_LIBRARY)
    } else {
        req.library_id.unwrap_or(USER_LIBRARY)
    };
    if parent_key.is_none()
        && collection_key.is_some()
        && req.library_id.is_some_and(|l| l != lib)
    {
        return Err(CoreError::http(
            400,
            "the collection is in another library",
        ));
    }
    assert_writable(db, lib)?;
    assert_files_writable(db, lib)?;

    let mut source: Option<&str> = None;
    if let Some(ref p) = req.path {
        if !is_abs_portable(p) {
            return Err(CoreError::http(400, "path must be an absolute path"));
        }
        if !fs.exists(p) || fs.file_size(p).is_err() {
            return Err(CoreError::http(404, "file not found"));
        }
        source = Some(p.as_str());
    }
    if mode == "linked_file" && source.is_none() {
        return Err(CoreError::http(400, "linked_file requires a local path"));
    }
    if mode == "imported_file" && source.is_none() && bytes.is_none() && req.data_base64.is_none() {
        return Err(CoreError::http(400, "dataBase64 or path is required"));
    }

    let raw_name = req
        .name
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| source.map(path_basename).filter(|s| !s.is_empty()))
        .unwrap_or("file");
    let name = safe_file_name(raw_name);
    let content_type = req
        .content_type
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "application/octet-stream")
        .unwrap_or_else(|| guess_content_type(&name))
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .to_owned();

    let mut key = generate_key();
    while !db
        .query_rows("SELECT 1 FROM items WHERE key = ?", &[SqlValue::Text(key.clone())])?
        .is_empty()
    {
        key = generate_key();
    }
    let now = resolve_now_iso(db, env.now_iso.as_deref());

    let cfg = env.files_config.clone().unwrap_or_default();
    let sv = env.storage_view.clone().unwrap_or_else(|| {
        storage_view_with(&cfg, env.db_file.as_deref(), None)
    });
    let own_dir = env
        .own_storage_dir
        .clone()
        .or_else(|| own_storage_dir(env.db_file.as_deref()));

    let stored: String;
    let mut final_mode = mode.to_owned();
    let db_path: String;
    let mut title = name.clone();
    let mut tag: Option<String> = None;
    let mut extra_copy: Option<String> = None;

    if mode == "imported_file" {
        let target = storage_target_for_with(
            db,
            &sv,
            own_dir.as_deref(),
            &TargetRequest {
                key: key.clone(),
                name: name.clone(),
                parent_key: parent_key.map(str::to_owned),
                collection_key: req.collection_key.clone().filter(|s| !s.is_empty()),
                force: req.force_storage == Some(true),
                keep_name: req.keep_name == Some(true),
            },
            &|p| fs.exists(p),
        )?;
        final_mode = target.mode;
        stored = target.path.clone();
        if let Some(t) = target.title {
            title = t;
        }
        tag = target.tag;

        let store_res = (|| -> CoreResult<()> {
            fs.create_dir_all(&target.dir)?;
            if let Some(src) = source {
                copy_verified_with(fs, src, &target.path)?;
            } else if let Some(raw_bytes) = bytes {
                fs.write_bytes(&target.path, raw_bytes)?;
                if fs.file_size(&target.path)? != raw_bytes.len() as u64 {
                    return Err(CoreError::Io(
                        "the stored file is not the size it should be".to_owned(),
                    ));
                }
            } else if let Some(ref b64) = req.data_base64 {
                let decoded = decode_base64(b64)?;
                fs.write_bytes(&target.path, &decoded)?;
                if fs.file_size(&target.path)? != decoded.len() as u64 {
                    return Err(CoreError::Io(
                        "the stored file is not the size it should be".to_owned(),
                    ));
                }
            }
            Ok(())
        })();
        if let Err(e) = store_res {
            let _ = fs.remove_file(&target.path);
            return Err(CoreError::http(500, format!("could not store the file: {e}")));
        }
        if let Some(ref cp) = target.copy_to
            && fs.create_dir_all(&cp.dir).is_ok()
            && copy_verified_with(fs, &target.path, &cp.path).is_ok()
        {
            extra_copy = Some(cp.path.clone());
        }
        db_path = if final_mode == "linked_file" {
            stored_form_for_new_link(&cfg, env.zotero_base.as_deref(), &stored)
        } else {
            stored.clone()
        };
    } else {
        stored = source.unwrap().to_owned();
        db_path = stored.clone();
    }

    let file_name = path_basename(&stored).to_owned();
    let mut data = Map::new();
    data.insert("key".into(), Value::String(key.clone()));
    data.insert("itemType".into(), Value::String("attachment".into()));
    data.insert("linkMode".into(), Value::String(final_mode.clone()));
    data.insert("title".into(), Value::String(title));
    data.insert("contentType".into(), Value::String(content_type.clone()));
    data.insert("filename".into(), Value::String(file_name));
    data.insert("tags".into(), Value::Array(Vec::new()));
    data.insert("relations".into(), Value::Object(Map::new()));
    data.insert(
        "collections".into(),
        Value::Array(
            collection_key
                .map(|c| vec![Value::String(c.to_owned())])
                .unwrap_or_default(),
        ),
    );
    data.insert("dateAdded".into(), Value::String(now.clone()));
    data.insert("dateModified".into(), Value::String(now.clone()));
    if let Some(pk) = parent_key {
        data.insert("parentItem".into(), Value::String(pk.to_owned()));
    }
    if final_mode == "linked_file" {
        data.insert("path".into(), Value::String(stored.clone()));
    }

    let cols = derive_columns(&data);
    let data_json = serde_json::to_string(&data)?;

    let tx_res = in_tx(db, || {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, 'attachment', ?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
            &[
                SqlValue::Text(key.clone()),
                parent_key
                    .map(|p| SqlValue::Text(p.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication
                    .map(SqlValue::Text)
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(data_json),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now.clone()),
                SqlValue::Integer(lib),
            ],
        )?;
        insert_attachment_row(
            db,
            &key,
            &final_mode,
            Some(&content_type),
            Some(&db_path),
            None,
        )?;
        if let Some(ck) = collection_key {
            db.execute(
                "INSERT INTO collection_items(collection_key, item_key) VALUES(?, ?)",
                &[SqlValue::Text(ck.to_owned()), SqlValue::Text(key.clone())],
            )?;
        }
        Ok(())
    });
    if let Err(e) = tx_res {
        if mode == "imported_file" {
            let _ = fs.remove_file(&stored);
        }
        if let Some(ref ec) = extra_copy {
            let _ = fs.remove_file(ec);
        }
        return Err(e);
    }

    if let Some(t) = tag {
        let _ = add_tags(db, &key, &[t]);
    }
    clear_file_cache();
    let _ = index_item(db, &key);
    get_item_detail(db, &key)?.ok_or_else(|| CoreError::Sql("created attachment missing".into()))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn add_file(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    req: &AddFileRequest,
    bytes: Option<&[u8]>,
) -> CoreResult<ItemDetail> {
    let fs = zn_db::files::storage::NativeFs;
    let env = AddFileEnv::native(db_file);
    add_file_with(db, &fs, req, bytes, &env)
}

fn validate_link_url(raw: &str) -> CoreResult<()> {
    let Some((scheme, rest)) = raw.split_once(':') else {
        return Err(CoreError::http(400, "invalid url"));
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return Err(CoreError::http(400, "invalid url"));
    };
    if !first.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return Err(CoreError::http(400, "invalid url"));
    }
    let lower_scheme = scheme.to_ascii_lowercase();
    if lower_scheme == "javascript" || lower_scheme == "data" {
        return Err(CoreError::http(400, "unsupported url scheme"));
    }
    if rest.is_empty() {
        return Err(CoreError::http(400, "invalid url"));
    }
    if matches!(lower_scheme.as_str(), "http" | "https" | "ftp" | "file") {
        let after_slashes = rest.strip_prefix("//").ok_or_else(|| CoreError::http(400, "invalid url"))?;
        let host = after_slashes.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() && lower_scheme != "file" {
            return Err(CoreError::http(400, "invalid url"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddLinkRequest {
    #[serde(default)]
    pub parent_key: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub collection_key: Option<String>,
    #[serde(default)]
    pub library_id: Option<i64>,
}

pub fn add_link(
    db: &dyn SqlBackend,
    req: &AddLinkRequest,
    now_iso: Option<&str>,
) -> CoreResult<ItemDetail> {
    let raw = req.url.as_deref().map(str::trim).unwrap_or("");
    if raw.is_empty() {
        return Err(CoreError::http(400, "url is required"));
    }
    validate_link_url(raw)?;
    let parent_key = req.parent_key.as_deref().filter(|s| !s.is_empty());
    if let Some(pk) = parent_key {
        check_parent(db, pk)?;
    }
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(raw);
    let now = resolve_now_iso(db, now_iso);
    let mut data = Map::new();
    data.insert("itemType".into(), Value::String("attachment".into()));
    data.insert("linkMode".into(), Value::String("linked_url".into()));
    data.insert("title".into(), Value::String(title.to_owned()));
    data.insert("url".into(), Value::String(raw.to_owned()));
    data.insert("accessDate".into(), Value::String(now));
    data.insert("contentType".into(), Value::String(String::new()));
    if let Some(pk) = parent_key {
        data.insert("parentItem".into(), Value::String(pk.to_owned()));
    } else if let Some(ck) = req.collection_key.as_deref().filter(|s| !s.is_empty()) {
        data.insert(
            "collections".into(),
            Value::Array(vec![Value::String(ck.to_owned())]),
        );
    }

    let detail = create_item(
        db,
        &data,
        if parent_key.is_some() {
            None
        } else {
            req.library_id
        },
        CreateItemOptions {
            key: None,
            now_iso: now_iso.map(str::to_owned),
        },
    )?;
    if let Some(k) = detail.data.get("key").and_then(Value::as_str) {
        let _ = index_item(db, k);
    }
    Ok(detail)
}

/// Move a standalone attachment or note under a top-level parent item.
pub fn reparent_item(
    db: &dyn SqlBackend,
    item_key: &str,
    parent_key: &str,
    now_iso: Option<&str>,
) -> CoreResult<()> {
    check_parent(db, parent_key)?;
    let item_lib = library_of_item(db, item_key)?;
    if let Some(il) = item_lib
        && Some(il) != library_of_item(db, parent_key)?
    {
        return Err(CoreError::http(
            400,
            "the item and its new parent are in different libraries",
        ));
    }
    assert_item_writable(db, item_key)?;
    let rows = db.query_rows(
        "SELECT data, parent_key, item_type FROM items WHERE key = ?",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(
            404,
            "standalone attachment or note not found",
        ));
    };
    let it = row.get_str("item_type").unwrap_or("");
    if it != "attachment" && it != "note" {
        return Err(CoreError::http(
            404,
            "standalone attachment or note not found",
        ));
    }
    if row.get_str("parent_key").is_some_and(|s| !s.is_empty()) {
        return Err(CoreError::http(400, "the item already has a parent"));
    }
    let mut data: Map<String, Value> = row
        .get_str("data")
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    data.insert("parentItem".into(), Value::String(parent_key.to_owned()));
    data.insert("collections".into(), Value::Array(Vec::new()));
    let modified = resolve_now_iso(db, now_iso);
    data.insert("dateModified".into(), Value::String(modified.clone()));
    let data_json = serde_json::to_string(&data)?;

    in_tx(db, || {
        db.execute(
            "UPDATE items SET parent_key = ?, data = ?, date_modified = ? WHERE key = ?",
            &[
                SqlValue::Text(parent_key.to_owned()),
                SqlValue::Text(data_json),
                SqlValue::Text(modified),
                SqlValue::Text(item_key.to_owned()),
            ],
        )?;
        db.execute(
            "DELETE FROM collection_items WHERE item_key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        Ok(())
    })?;
    clear_file_cache();
    let _ = index_item(db, parent_key);
    let _ = index_item(db, item_key);
    Ok(())
}

// -----------------------------------------------------------------------------
// Multipart parser & HTTP API handler (api.ts)
// -----------------------------------------------------------------------------

struct MultipartPart {
    name: String,
    filename: Option<String>,
    content_type: Option<String>,
    data: Vec<u8>,
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|rel| from + rel)
}

fn parse_multipart_form(content_type: &str, body: &[u8]) -> Option<Vec<MultipartPart>> {
    let boundary = content_type
        .split(';')
        .skip(1)
        .find_map(|param| {
            let p = param.trim();
            let (k, v) = p.split_once('=')?;
            if k.trim().eq_ignore_ascii_case("boundary") {
                Some(v.trim().trim_matches('"').to_owned())
            } else {
                None
            }
        })?;
    if boundary.is_empty() {
        return None;
    }
    let delim = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let mut pos = find_bytes(body, &delim, 0)?;
    loop {
        pos += delim.len();
        if body[pos..].starts_with(b"--") {
            break;
        }
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else if body[pos..].starts_with(b"\n") {
            pos += 1;
        }
        let header_end = find_bytes(body, b"\r\n\r\n", pos)
            .map(|i| (i, 4))
            .or_else(|| find_bytes(body, b"\n\n", pos).map(|i| (i, 2)))?;
        let headers_str = String::from_utf8_lossy(&body[pos..header_end.0]);
        let data_start = header_end.0 + header_end.1;
        let next_delim = find_bytes(body, &delim, data_start)?;
        let mut data_end = next_delim;
        if data_end >= 2 && &body[data_end - 2..data_end] == b"\r\n" {
            data_end -= 2;
        } else if data_end >= 1 && body[data_end - 1] == b'\n' {
            data_end -= 1;
        }

        let mut name = String::new();
        let mut filename = None;
        let mut part_ct = None;
        for line in headers_str.lines() {
            if let Some((hk, hv)) = line.split_once(':') {
                if hk.trim().eq_ignore_ascii_case("content-disposition") {
                    for seg in hv.split(';') {
                        let s = seg.trim();
                        if let Some((pk, pv)) = s.split_once('=') {
                            let pk_l = pk.trim().to_ascii_lowercase();
                            let val = pv.trim().trim_matches('"').to_owned();
                            if pk_l == "name" {
                                name = val;
                            } else if pk_l == "filename" {
                                filename = Some(val);
                            }
                        }
                    }
                } else if hk.trim().eq_ignore_ascii_case("content-type") {
                    part_ct = Some(hv.trim().to_owned());
                }
            }
        }
        parts.push(MultipartPart {
            name,
            filename,
            content_type: part_ct,
            data: body[data_start..data_end].to_vec(),
        });
        pos = next_delim;
    }
    Some(parts)
}

fn read_json_object(req: &ApiRequest) -> CoreResult<Map<String, Value>> {
    let val: Value = req
        .body
        .as_deref()
        .and_then(|b| serde_json::from_slice(b).ok())
        .ok_or_else(|| CoreError::http(400, "invalid JSON body"))?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(CoreError::http(400, "body must be an object")),
    }
}

fn core_error_message(e: CoreError) -> String {
    match e {
        CoreError::Http { message, .. } => message,
        other => other.to_string(),
    }
}

/// File name for a downloaded PDF: the URL's last path segment when it names a `.pdf`, else `document.pdf`.
fn pdf_name_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let seg = path.rsplit('/').next().unwrap_or("");
    if seg.to_ascii_lowercase().ends_with(".pdf") && seg.len() > 4 {
        seg.to_owned()
    } else {
        "document.pdf".to_owned()
    }
}

/// Download `pdf_url` through `http` and verify its `%PDF-` signature without touching SQLite.
pub fn download_pdf_bytes(
    http: &dyn HttpBackend,
    net_opts: &NetOptions,
    pdf_url: &str,
) -> Result<(String, Vec<u8>), String> {
    let url = validate_fetch_url(pdf_url).map_err(core_error_message)?;
    // Fail fast on publisher 403/503/Cloudflare blocks so fallback sources run promptly.
    let fast_net = NetOptions {
        retries: 0,
        ..net_opts.clone()
    };
    let bytes = http_get_bytes(http, &url, "application/pdf, */*;q=0.5", &fast_net)
        .map_err(|e| format!("PDF download failed: {}", core_error_message(e)))?
        .ok_or_else(|| "PDF download failed: not found (HTTP 404)".to_owned())?;
    if !bytes.starts_with(b"%PDF-") {
        return Err("The PDF link did not return a PDF file".to_owned());
    }
    Ok((pdf_name_from_url(&url), bytes))
}

/// Download `pdf_url` through `http` and store it as an imported PDF attachment of `parent_key`.
/// Errors are user-facing messages: the parent item is already saved when this runs.
fn store_pdf_bytes(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    env: &AddFileEnv,
    parent_key: &str,
    name: String,
    bytes: &[u8],
) -> Result<ItemDetail, String> {
    let req = AddFileRequest {
        mode: Some("imported_file".into()),
        name: Some(name),
        content_type: Some("application/pdf".into()),
        parent_key: Some(parent_key.to_owned()),
        ..Default::default()
    };
    add_file_with(db, fs, &req, Some(bytes), env)
        .map_err(|e| format!("Could not store the PDF: {}", core_error_message(e)))
}

#[cfg(test)]
struct PdfAttempts<'a> {
    db: &'a dyn SqlBackend,
    http: &'a dyn HttpBackend,
    fs: &'a dyn FsBackend,
    env: &'a AddFileEnv,
    parent_key: &'a str,
}

#[cfg(test)]
impl<'a> PdfAttempts<'a> {
    fn new(
        db: &'a dyn SqlBackend,
        http: &'a dyn HttpBackend,
        fs: &'a dyn FsBackend,
        env: &'a AddFileEnv,
        parent_key: &'a str,
    ) -> Self {
        Self { db, http, fs, env, parent_key }
    }

    fn attach(
        self,
        net_opts: &NetOptions,
        email: Option<&str>,
        direct_url: Option<&str>,
        ids: &OaIdentifiers,
    ) -> Result<ItemDetail, Option<String>> {
        fetch_pdf_bytes_with_ids(self.http, net_opts, email, direct_url, ids)
            .and_then(|(name, bytes)| {
                store_pdf_bytes(self.db, self.fs, self.env, self.parent_key, name, &bytes)
                    .map_err(Some)
            })
    }
}

// -----------------------------------------------------------------------------
// Open-access PDF fallback for `POST /api/add/url`
// -----------------------------------------------------------------------------

/// Most PDF downloads one capture may try across the page's own link and the open-access sources.
const MAX_PDF_ATTEMPTS: usize = 6;

const NO_OPEN_ACCESS_PDF: &str = "No open-access PDF was found for this item";

/// Scholarly identifiers the open-access sources can search by.
#[derive(Debug, Default, PartialEq, Eq)]
struct OaIdentifiers {
    doi: Option<String>,
    pmid: Option<String>,
    pmcid: Option<String>,
    arxiv: Option<String>,
}

impl OaIdentifiers {
    fn is_empty(&self) -> bool {
        self.doi.is_none() && self.pmid.is_none() && self.pmcid.is_none() && self.arxiv.is_none()
    }
}

fn leading_digits(s: &str) -> Option<String> {
    let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

/// Value of the first `Label: value` line of an Extra field (label matched case-insensitively).
fn extra_line_value<'a>(extra: &'a str, label: &str) -> Option<&'a str> {
    extra.lines().find_map(|line| {
        let line = line.trim();
        let head = line.get(..label.len())?;
        if !head.eq_ignore_ascii_case(label) {
            return None;
        }
        let value = line[label.len()..].strip_prefix(':')?.trim();
        (!value.is_empty()).then_some(value)
    })
}

/// Read DOI, PMID, PMCID, and arXiv ID from a saved item (fields, Extra lines, and page URL).
fn oa_identifiers(data: &Map<String, Value>) -> OaIdentifiers {
    let field = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or("");
    let extra = field("extra");
    let url = field("url");
    let url_lower = url.to_ascii_lowercase();
    let doi = item_doi(data);

    let pmid = extra_line_value(extra, "PMID").and_then(leading_digits).or_else(|| {
        url_lower
            .split_once("pubmed.ncbi.nlm.nih.gov/")
            .and_then(|(_, rest)| leading_digits(rest))
    });
    let pmcid = extra_line_value(extra, "PMCID")
        .and_then(|v| {
            let prefix = v.get(..3)?;
            if !prefix.eq_ignore_ascii_case("pmc") {
                return None;
            }
            leading_digits(&v[3..])
        })
        .or_else(|| {
            url_lower
                .split_once("/articles/pmc")
                .and_then(|(_, rest)| leading_digits(rest))
        })
        .map(|digits| format!("PMC{digits}"));
    let arxiv = find_arxiv_id(&format!("{}\n{extra}\n{url}", field("archiveID"))).or_else(|| {
        doi.as_deref()
            .and_then(|d| d.strip_prefix("10.48550/arxiv."))
            .map(str::to_owned)
    });
    OaIdentifiers {
        doi,
        pmid,
        pmcid,
        arxiv,
    }
}

fn arxiv_pdf_url(id: &str) -> String {
    format!("https://arxiv.org/pdf/{id}.pdf")
}

fn pmc_render_url(pmcid: &str) -> String {
    format!("https://europepmc.org/backend/ptpmcrender.fcgi?accid={pmcid}&blobtype=pdf")
}

/// Europe PMC full-text PDFs for a DOI or PMID: the PMC render link and open-access PDF links.
fn europe_pmc_pdf_urls(
    http: &dyn HttpBackend,
    net: &NetOptions,
    ids: &OaIdentifiers,
) -> CoreResult<Vec<String>> {
    let query = if let Some(doi) = &ids.doi {
        format!("DOI:\"{doi}\"")
    } else if let Some(pmid) = &ids.pmid {
        format!("EXT_ID:{pmid} AND SRC:MED")
    } else {
        return Ok(Vec::new());
    };
    let url = format!(
        "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query={}&format=json&resultType=core&pageSize=1",
        encode_uri_component(&query)
    );
    let Some(res) = get_json(http, &url, net)? else {
        return Ok(Vec::new());
    };
    let Some(hit) = res
        .get("resultList")
        .and_then(|l| l.get("result"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    else {
        return Ok(Vec::new());
    };
    let mut urls = Vec::new();
    if let Some(pmcid) = hit
        .get("pmcid")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
    {
        urls.push(pmc_render_url(pmcid));
    }
    let listed = hit
        .get("fullTextUrlList")
        .and_then(|l| l.get("fullTextUrl"))
        .and_then(Value::as_array);
    for entry in listed.into_iter().flatten() {
        let text = |k: &str| entry.get(k).and_then(Value::as_str).unwrap_or("");
        if text("documentStyle").eq_ignore_ascii_case("pdf")
            && text("availabilityCode").eq_ignore_ascii_case("OA")
            && !text("url").is_empty()
        {
            urls.push(text("url").to_owned());
        }
    }
    Ok(urls)
}

/// Unpaywall's best open-access PDF location first, then the other open-access locations.
fn unpaywall_pdf_urls(
    http: &dyn HttpBackend,
    net: &NetOptions,
    doi: &str,
    email: &str,
) -> CoreResult<Vec<String>> {
    let url = format!(
        "https://api.unpaywall.org/v2/{}?email={}",
        encode_uri_component(doi).replace("%2F", "/"),
        encode_uri_component(email)
    );
    let Some(res) = get_json(http, &url, net)? else {
        return Ok(Vec::new());
    };
    let others = res
        .get("oa_locations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    Ok(res
        .get("best_oa_location")
        .into_iter()
        .chain(others)
        .filter_map(|loc| loc.get("url_for_pdf").and_then(Value::as_str))
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Crossref: a registered arXiv preprint of the work, then the publisher's PDF links.
fn crossref_pdf_urls(
    http: &dyn HttpBackend,
    net: &NetOptions,
    mailto: Option<&str>,
    doi: &str,
) -> CoreResult<Vec<String>> {
    let Some(work) = crossref_work(http, doi, mailto, net)? else {
        return Ok(Vec::new());
    };
    let mut urls = Vec::new();
    let preprints = work
        .get("relation")
        .and_then(|r| r.get("has-preprint"))
        .and_then(Value::as_array);
    for rel in preprints.into_iter().flatten() {
        let id = rel
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_doi = rel.get("id-type").and_then(Value::as_str) == Some("doi");
        if is_doi && let Some(arxiv) = id.strip_prefix("10.48550/arxiv.") {
            urls.push(arxiv_pdf_url(arxiv));
        }
    }
    let links = work.get("link").and_then(Value::as_array);
    for link in links.into_iter().flatten() {
        let is_pdf = link
            .get("content-type")
            .and_then(Value::as_str)
            .is_some_and(|c| c.eq_ignore_ascii_case("application/pdf"));
        if is_pdf && let Some(url) = link.get("URL").and_then(Value::as_str) {
            urls.push(url.to_owned());
        }
    }
    Ok(urls)
}

#[derive(Clone, Copy)]
enum OaLookup {
    EuropePmc,
    Unpaywall,
    Crossref,
}

/// Download the page's own PDF link, else an open-access copy found by identifier, without
/// touching SQLite.
///
/// Sources, in order: arXiv, the PMC render link, Europe PMC, Unpaywall (needs `email`), and
/// Crossref. Every PDF must start with `%PDF-`. `Err` carries the page-link failure when there
/// was one, else a notice that no open-access copy exists, else `None` when nothing was tried.
fn fetch_pdf_bytes_with_ids(
    http: &dyn HttpBackend,
    net_opts: &NetOptions,
    email: Option<&str>,
    direct_url: Option<&str>,
    ids: &OaIdentifiers,
) -> Result<(String, Vec<u8>), Option<String>> {
    let mut tried = HashSet::new();
    let mut direct_error = None;
    if let Some(url) = direct_url {
        tried.insert(url.to_owned());
        match download_pdf_bytes(http, net_opts, url) {
            Ok(pdf) => return Ok(pdf),
            Err(msg) => direct_error = Some(msg),
        }
    }
    if ids.is_empty() {
        return Err(direct_error);
    }

    // Best-effort sources fail fast: no retries or back-off sleeps.
    let oa_net = NetOptions {
        retries: 0,
        ..net_opts.clone()
    };
    let mut try_urls = |urls: Vec<String>| -> Option<(String, Vec<u8>)> {
        for url in urls {
            if tried.len() >= MAX_PDF_ATTEMPTS {
                return None;
            }
            if !tried.insert(url.clone()) {
                continue;
            }
            if let Ok(pdf) = download_pdf_bytes(http, &oa_net, &url) {
                return Some(pdf);
            }
        }
        None
    };
    if let Some(id) = &ids.arxiv
        && let Some(pdf) = try_urls(vec![arxiv_pdf_url(id)])
    {
        return Ok(pdf);
    }
    if let Some(pmcid) = &ids.pmcid
        && let Some(pdf) = try_urls(vec![pmc_render_url(pmcid)])
    {
        return Ok(pdf);
    }
    for lookup in [OaLookup::EuropePmc, OaLookup::Unpaywall, OaLookup::Crossref] {
        let found = match (lookup, ids.doi.as_deref(), email) {
            (OaLookup::EuropePmc, _, _) => europe_pmc_pdf_urls(http, &oa_net, ids),
            (OaLookup::Unpaywall, Some(doi), Some(email)) => {
                unpaywall_pdf_urls(http, &oa_net, doi, email)
            }
            (OaLookup::Crossref, Some(doi), _) => crossref_pdf_urls(http, &oa_net, email, doi),
            _ => Ok(Vec::new()),
        };
        match found {
            Ok(urls) => {
                if let Some(pdf) = try_urls(urls) {
                    return Ok(pdf);
                }
            }
            // No outbound network: the remaining sources cannot answer either.
            Err(CoreError::Unsupported(_)) => break,
            Err(_) => {}
        }
    }
    Err(Some(direct_error.unwrap_or_else(|| NO_OPEN_ACCESS_PDF.to_owned())))
}

/// Find and download a PDF for `data` without touching SQLite, reusing the same source order
/// as `POST /api/add/url` (direct URL, arXiv, PMC render, Europe PMC, Unpaywall, Crossref).
pub fn fetch_pdf_bytes_for_item(
    http: &dyn HttpBackend,
    net_opts: &NetOptions,
    email: Option<&str>,
    direct_url: Option<&str>,
    data: &Map<String, Value>,
) -> Result<(String, Vec<u8>), String> {
    let ids = oa_identifiers(data);
    fetch_pdf_bytes_with_ids(http, net_opts, email, direct_url, &ids)
        .map_err(|opt| opt.unwrap_or_else(|| NO_OPEN_ACCESS_PDF.to_owned()))
}

/// The item a requested PDF belongs to, with its identifiers: the new item, or the existing
/// duplicate when it has no stored PDF yet. `None` when there is nothing to attach to.
fn pdf_attach_target(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    env: &AddFileEnv,
    r: &AddByUrlResult,
) -> CoreResult<Option<(String, OaIdentifiers)>> {
    if let Some(item) = &r.item {
        let Some(key) = item.data.get("key").and_then(Value::as_str) else {
            return Ok(None);
        };
        return Ok(Some((key.to_owned(), oa_identifiers(&item.data))));
    }
    let Some(key) = r.existing_key.as_deref() else {
        return Ok(None);
    };
    let Some(detail) = get_item_detail_fs(db, key, env.base_dir.as_deref(), fs)? else {
        return Ok(None);
    };
    let has_stored_pdf = detail.children.iter().any(|c| {
        c.item_type == "attachment"
            && c.has_file
            && c.content_type
                .as_deref()
                .is_some_and(|ct| ct.eq_ignore_ascii_case("application/pdf"))
    });
    if has_stored_pdf {
        return Ok(None);
    }
    Ok(Some((key.to_owned(), oa_identifiers(&detail.data))))
}

pub fn handle_add_items_api(
    db: &dyn SqlBackend,
    http: &dyn HttpBackend,
    fs: &dyn FsBackend,
    req: &ApiRequest,
    env: &AddFileEnv,
    net_opts: &NetOptions,
    extract_hook: Option<&mut dyn FnMut(&dyn SqlBackend, &str) -> CoreResult<()>>,
) -> Option<ApiResponse> {
    if !req.path.starts_with("/api/add/") {
        return None;
    }
    let route = req.path["/api/add/".len()..].trim_end_matches('/');
    if !matches!(
        route,
        "identifier"
            | "file"
            | "link"
            | "retrieve-metadata"
            | "inspect-pdf"
            | "create-parent"
            | "url"
    ) {
        return Some(json_response(404, &json!({ "error": "not found" })));
    }
    if req.method.to_ascii_uppercase() != "POST" {
        return Some(json_response(405, &json!({ "error": "method not allowed" })));
    }

    let mailto = mailto_for(env.db_file.as_deref(), Some(fs));
    let res: CoreResult<ApiResponse> = (|| {
        match route {
            "identifier" => {
                let b = read_json_object(req)?;
                let text = b
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CoreError::http(400, "text is required"))?;
                let coll = match b.get("collectionKey") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.as_str()),
                    Some(_) => {
                        return Err(CoreError::http(400, "collectionKey must be a string"))
                    }
                };
                let auto_tag = b.get("autoTag").and_then(Value::as_bool) != Some(false);
                let lib = match b.get("library") {
                    Some(v) if !v.is_null() => Some(resolve_library_value(db, v)?),
                    _ => None,
                };
                let r = add_by_identifier(
                    db,
                    http,
                    text,
                    coll,
                    auto_tag,
                    lib,
                    mailto.as_deref(),
                    net_opts,
                )?;
                Ok(json_response(200, &r))
            }
            "url" => {
                let b = read_json_object(req)?;
                let lib = match b.get("library") {
                    Some(v) if !v.is_null() => Some(resolve_library_value(db, v)?),
                    _ => None,
                };
                let mut parsed: AddByUrlRequest = serde_json::from_value(Value::Object(b))
                    .map_err(|e| CoreError::http(400, e.to_string()))?;
                if lib.is_some() {
                    parsed.library_id = lib;
                }
                let mut r = add_by_url(db, http, &parsed, mailto.as_deref(), net_opts)?;
                if parsed.attach_pdf == Some(true)
                    && let Some((parent_key, ids)) = pdf_attach_target(db, fs, env, &r)?
                {
                    let attached = fetch_pdf_bytes_with_ids(
                        http,
                        net_opts,
                        mailto.as_deref(),
                        r.pdf_url.as_deref(),
                        &ids,
                    )
                    .and_then(|(name, bytes)| {
                        store_pdf_bytes(db, fs, env, &parent_key, name, &bytes).map_err(Some)
                    });
                    match attached {
                        Ok(att) => {
                            r.pdf_attached = Some(true);
                            r.pdf_attachment_key =
                                att.data.get("key").and_then(Value::as_str).map(str::to_owned);
                            r.pdf_error = None;
                        }
                        Err(msg) => {
                            r.pdf_attached = Some(false);
                            r.pdf_error = msg;
                        }
                    }
                }
                let status = if r.item.is_some() { 201 } else { 200 };
                Ok(json_response(status, &r))
            }
            "create-parent" => {
                let b = read_json_object(req)?;
                let parsed: CreateParentRequest = serde_json::from_value(Value::Object(b))
                    .map_err(|e| CoreError::http(400, e.to_string()))?;
                let r = create_parent(
                    db,
                    http,
                    &parsed,
                    mailto.as_deref(),
                    net_opts,
                    env,
                )?;
                Ok(json_response(201, &r))
            }
            "link" => {
                let b = read_json_object(req)?;
                let lib = match b.get("library") {
                    Some(v) if !v.is_null() => Some(resolve_library_value(db, v)?),
                    _ => None,
                };
                let mut parsed: AddLinkRequest = serde_json::from_value(Value::Object(b))
                    .map_err(|e| CoreError::http(400, e.to_string()))?;
                if lib.is_some() {
                    parsed.library_id = lib;
                }
                let d = add_link(db, &parsed, env.now_iso.as_deref())?;
                Ok(json_response(201, &d))
            }
            "inspect-pdf" => {
                let b = read_json_object(req)?;
                if let Some(b64) = b
                    .get("dataBase64")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let bytes = decode_base64(b64)?;
                    let (hints, _) = inspect_pdf_bytes_hints(&bytes)?;
                    return Ok(json_response(200, &hints));
                }
                let key = b
                    .get("attachmentKey")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::http(400, "attachmentKey or dataBase64 is required")
                    })?;
                let hints = inspect_pdf_attachment(db, fs, key, env)?;
                Ok(json_response(200, &hints))
            }
            "retrieve-metadata" => {
                let b = read_json_object(req)?;
                let Some(arr) = b.get("attachmentKeys").and_then(Value::as_array) else {
                    return Err(CoreError::http(
                        400,
                        "attachmentKeys must be a non-empty array of strings",
                    ));
                };
                let mut keys = Vec::with_capacity(arr.len());
                for v in arr {
                    let Some(s) = v.as_str() else {
                        return Err(CoreError::http(
                            400,
                            "attachmentKeys must be a non-empty array of strings",
                        ));
                    };
                    keys.push(s.to_owned());
                }
                let ropts = RetrieveOptions {
                    rename: b.get("rename").and_then(Value::as_bool) != Some(false),
                    auto_tag: b.get("autoTag").and_then(Value::as_bool) != Some(false),
                    mailto: mailto.clone(),
                    net: net_opts.clone(),
                };
                let r = retrieve_metadata(db, http, Some(fs), &keys, &ropts, env, extract_hook)?;
                Ok(json_response(200, &r))
            }
            "file" => {
                let ct_raw = header(req, "content-type").unwrap_or("");
                let ct = ct_raw.to_ascii_lowercase();
                if ct.starts_with("multipart/form-data") {
                    let body = req.body.as_deref().unwrap_or(&[]);
                    let parts = parse_multipart_form(ct_raw, body)
                        .ok_or_else(|| CoreError::http(400, "invalid multipart form"))?;
                    let str_field = |n: &str| -> Option<String> {
                        parts
                            .iter()
                            .find(|p| p.name == n && p.filename.is_none())
                            .and_then(|p| String::from_utf8(p.data.clone()).ok())
                            .filter(|s| !s.is_empty())
                    };
                    let lib = match str_field("library") {
                        Some(s) => Some(zn_db::db::libraries::resolve_library_str(
                            db,
                            Some(&s),
                        )?),
                        None => None,
                    };
                    let mut opts = AddFileRequest {
                        mode: str_field("mode"),
                        parent_key: str_field("parentKey"),
                        collection_key: str_field("collectionKey"),
                        path: str_field("path"),
                        library_id: lib,
                        ..Default::default()
                    };
                    if let Some(f) = parts.iter().find(|p| p.name == "file" && p.filename.is_some()) {
                        opts.name = f.filename.clone();
                        opts.content_type = f.content_type.clone();
                        let d = add_file_with(db, fs, &opts, Some(&f.data), env)?;
                        Ok(json_response(201, &d))
                    } else {
                        let d = add_file_with(db, fs, &opts, None, env)?;
                        Ok(json_response(201, &d))
                    }
                } else {
                    let b = read_json_object(req)?;
                    let lib = match b.get("library") {
                        Some(v) if !v.is_null() => Some(resolve_library_value(db, v)?),
                        _ => None,
                    };
                    let mut parsed: AddFileRequest = serde_json::from_value(Value::Object(b))
                        .map_err(|e| CoreError::http(400, e.to_string()))?;
                    if lib.is_some() {
                        parsed.library_id = lib;
                    }
                    let d = add_file_with(db, fs, &parsed, None, env)?;
                    Ok(json_response(201, &d))
                }
            }
            _ => unreachable!(),
        }
    })();

    Some(match res {
        Ok(r) => r,
        Err(e) => error_response(&e),
    })
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::items::create_item;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashMap};

    #[test]
    fn check_new_file_refuses_what_add_file_refuses() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute_batch(
            "INSERT INTO libraries(id, type, name, editable, files_editable) VALUES(2, 'group', 'No files', 1, 0), (3, 'group', 'Read only', 0, 0);
             INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id) VALUES
             ('ARTICLE1', 'journalArticle', NULL, '', '{}', '', '', 0, 1),
             ('ATTACHM1', 'attachment', 'ARTICLE1', '', '{}', '', '', 0, 1),
             ('ARTICLE2', 'journalArticle', NULL, '', '{}', '', '', 0, 2),
             ('ARTICLE3', 'journalArticle', NULL, '', '{}', '', '', 0, 3);",
        )
        .unwrap();
        assert!(check_new_file(&db, "ARTICLE1", "/papers/a.pdf").is_ok());
        assert!(check_new_file(&db, "ARTICLE1", "C:\\papers\\a.pdf").is_ok());
        for (parent, path) in [
            ("ARTICLE1", "papers/a.pdf"),
            ("ATTACHM1", "/papers/a.pdf"),
            ("NOTHERE1", "/papers/a.pdf"),
            ("ARTICLE2", "/papers/a.pdf"),
            ("ARTICLE3", "/papers/a.pdf"),
        ] {
            assert!(check_new_file(&db, parent, path).is_err(), "{path} below {parent}");
        }
    }

    #[test]
    fn check_parent_refuses_trashed_item() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute_batch(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id) VALUES
             ('TRASHED1', 'journalArticle', NULL, '', '{}', '', '', 1, 1);",
        )
        .unwrap();
        let err = check_new_file(&db, "TRASHED1", "/papers/a.pdf").unwrap_err();
        assert!(err.to_string().contains("Trash"), "{err}");

        let fs = MemFs::new();
        fs.write_bytes("/papers/a.pdf", b"pdf").unwrap();
        let req = AddFileRequest {
            path: Some("/papers/a.pdf".to_owned()),
            parent_key: Some("TRASHED1".to_owned()),
            ..Default::default()
        };
        let err = add_file_with(&db, &fs, &req, None, &AddFileEnv::default()).unwrap_err();
        assert!(err.to_string().contains("Trash"), "{err}");
    }

    #[test]
    fn windows_extended_length_paths_are_accepted() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute_batch(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id) VALUES
             ('ARTICLE1', 'journalArticle', NULL, '', '{}', '', '', 0, 1);",
        )
        .unwrap();
        for ok in [
            r"\\?\C:\papers\a.pdf",
            r"\\?\d:\papers\a.pdf",
            r"\\?\UNC\server\share\a.pdf",
            r"\\?\unc\server\share\a.pdf",
        ] {
            assert!(check_new_file(&db, "ARTICLE1", ok).is_ok(), "{ok}");
        }
        for bad in [
            r"\\?\",
            r"\\?\relative\a.pdf",
            r"\\?\C:rel.pdf",
            r"\\?\C:/papers/a.pdf",
            r"\\?\UNC\",
            r"\\?\UNC\?bad",
            r"\\?\\\server\share\a.pdf",
            "\\\\?\\C:\\papers\\a\0.pdf",
        ] {
            assert!(check_new_file(&db, "ARTICLE1", bad).is_err(), "{bad}");
        }
    }

    struct MemFs {
        files: RefCell<HashMap<String, Vec<u8>>>,
    }
    impl MemFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(HashMap::new()),
            }
        }
        fn norm(p: &str) -> String {
            p.replace('\\', "/")
        }
    }
    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.files
                .borrow()
                .get(&Self::norm(path))
                .cloned()
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.files.borrow_mut().insert(Self::norm(path), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.files.borrow().contains_key(&Self::norm(path))
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.files.borrow_mut().remove(&Self::norm(path));
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.files
                .borrow()
                .get(&Self::norm(path))
                .map(|b| b.len() as u64)
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
    }

    struct EmptyHttp;
    impl HttpBackend for EmptyHttp {
        fn send(&self, _req: zn_base::traits::HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
            Ok(zn_base::traits::HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    #[test]
    fn safe_file_name_and_mime() {
        assert_eq!(safe_file_name("my:file?.bin"), "myfile.bin");
        assert_eq!(safe_file_name("CON.pdf"), "_CON.pdf");
        assert_eq!(safe_file_name("...   "), "file");
        assert_eq!(guess_content_type("paper.PDF"), "application/pdf");
        assert_eq!(guess_content_type("unknown.xyz"), "application/octet-stream");
    }

    #[test]
    fn add_file_imported_linked_and_multipart() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_collection(
            &db,
            "Coll",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Parent" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("PARENT01".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let fs = MemFs::new();
        let env = AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        };

        let d = add_file_with(
            &db,
            &fs,
            &AddFileRequest {
                name: Some("my:file?.bin".into()),
                data_base64: Some("AQID+g==".into()),
                parent_key: Some("PARENT01".into()),
                ..Default::default()
            },
            None,
            &env,
        )
        .unwrap();
        assert_eq!(d.data["linkMode"], "imported_file");
        assert_eq!(d.data["parentItem"], "PARENT01");
        assert_eq!(d.data["filename"], "myfile.bin");
        let k = d.data["key"].as_str().unwrap();
        assert_eq!(
            fs.read_bytes(&format!("/mem/storage/{k}/myfile.bin")).unwrap(),
            vec![1, 2, 3, 250]
        );

        // Linked file
        fs.write_bytes("/mem/paper.pdf", b"%PDF-1.4").unwrap();
        let lnk = add_file_with(
            &db,
            &fs,
            &AddFileRequest {
                mode: Some("linked_file".into()),
                path: Some("/mem/paper.pdf".into()),
                collection_key: Some("COLLAAA1".into()),
                ..Default::default()
            },
            None,
            &env,
        )
        .unwrap();
        assert_eq!(lnk.data["linkMode"], "linked_file");
        assert_eq!(lnk.data["path"], "/mem/paper.pdf");
        assert_eq!(lnk.collections, vec!["COLLAAA1"]);

        // Multipart route
        let mp_body = concat!(
            "--BOUND123\r\n",
            "Content-Disposition: form-data; name=\"file\"; filename=\"up.txt\"\r\n",
            "Content-Type: text/plain\r\n\r\n",
            "\x09\x09\r\n",
            "--BOUND123\r\n",
            "Content-Disposition: form-data; name=\"collectionKey\"\r\n\r\n",
            "COLLAAA1\r\n",
            "--BOUND123--\r\n"
        );
        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".into(),
            "multipart/form-data; boundary=BOUND123".into(),
        );
        let mp_req = ApiRequest {
            method: "POST".into(),
            path: "/api/add/file".into(),
            query: BTreeMap::new(),
            headers,
            body: Some(mp_body.as_bytes().to_vec()),
        };
        let mp_res = handle_add_items_api(
            &db,
            &EmptyHttp,
            &fs,
            &mp_req,
            &env,
            &NetOptions::default(),
            None,
        )
        .unwrap();
        assert_eq!(mp_res.status, 201);
        let mp_json: Value = serde_json::from_slice(&mp_res.body).unwrap();
        assert_eq!(mp_json["data"]["contentType"], "text/plain");
        assert_eq!(mp_json["collections"][0], "COLLAAA1");
    }

    #[test]
    fn add_link_validation_and_route_errors() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let env = AddFileEnv::default();

        let bad_js = add_link(
            &db,
            &AddLinkRequest {
                url: Some("javascript:alert(1)".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap_err();
        assert!(matches!(bad_js, CoreError::Http { status: 400, .. }));

        let ok = add_link(
            &db,
            &AddLinkRequest {
                url: Some("https://example.org/a".into()),
                title: Some("Example".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(ok.data["linkMode"], "linked_url");
        assert_eq!(ok.data["title"], "Example");

        let unknown_route = ApiRequest {
            method: "POST".into(),
            path: "/api/add/zzz".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: Some(b"{}".to_vec()),
        };
        assert_eq!(
            handle_add_items_api(
                &db,
                &EmptyHttp,
                &fs,
                &unknown_route,
                &env,
                &NetOptions::default(),
                None,
            )
            .unwrap()
            .status,
            404
        );

        let wrong_method = ApiRequest {
            method: "GET".into(),
            path: "/api/add/identifier".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
        };
        assert_eq!(
            handle_add_items_api(
                &db,
                &EmptyHttp,
                &fs,
                &wrong_method,
                &env,
                &NetOptions::default(),
                None,
            )
            .unwrap()
            .status,
            405
        );
    }

    /// The local API (not the browser connector host, which refuses every `path`) accepts a linked file by absolute
    /// path: 201 when the file is there, 400 for a relative path, 404 for a missing file or an unknown parent.
    #[test]
    fn add_file_route_links_an_absolute_local_path_and_keeps_the_path_checks() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let env = AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        };
        fs.write_bytes("/mem/paper.pdf", b"%PDF-1.4").unwrap();
        let post = |body: Value| {
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_owned(), "application/json".to_owned());
            let req = ApiRequest {
                method: "POST".into(),
                path: "/api/add/file".into(),
                query: BTreeMap::new(),
                headers,
                body: Some(serde_json::to_vec(&body).unwrap()),
            };
            handle_add_items_api(&db, &EmptyHttp, &fs, &req, &env, &NetOptions::default(), None)
                .unwrap()
        };

        let ok = post(json!({ "mode": "linked_file", "path": "/mem/paper.pdf" }));
        assert_eq!(ok.status, 201);
        let detail: Value = serde_json::from_slice(&ok.body).unwrap();
        assert_eq!(detail["data"]["linkMode"], "linked_file");
        assert_eq!(detail["data"]["path"], "/mem/paper.pdf");
        assert!(!fs.exists(&format!(
            "/mem/storage/{}/paper.pdf",
            detail["data"]["key"].as_str().unwrap()
        )));

        assert_eq!(
            post(json!({ "mode": "linked_file", "path": "relative.pdf" })).status,
            400
        );
        assert_eq!(
            post(json!({ "mode": "linked_file", "path": "/mem/missing.pdf" })).status,
            404
        );
        assert_eq!(
            post(json!({ "name": "a.txt", "dataBase64": "AA==", "parentKey": "NOPE0000" })).status,
            404
        );
    }

    #[test]
    fn add_url_route_extracts_html_and_validates_inputs() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let env = AddFileEnv::default();
        let post = |body: Value| {
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_owned(), "application/json".to_owned());
            let req = ApiRequest {
                method: "POST".into(),
                path: "/api/add/url".into(),
                query: BTreeMap::new(),
                headers,
                body: Some(serde_json::to_vec(&body).unwrap()),
            };
            handle_add_items_api(&db, &EmptyHttp, &fs, &req, &env, &NetOptions::default(), None)
                .unwrap()
        };

        // Missing url and html -> 400
        assert_eq!(post(json!({})).status, 400);
        // Unsupported scheme -> 400
        assert_eq!(post(json!({ "url": "javascript:alert(1)" })).status, 400);

        // Inline HTML capture -> 201 Created, second capture with same DOI -> 200 existingKey
        let html = concat!(
            "<meta name=\"citation_title\" content=\"Clean Room Metadata\">",
            "<meta name=\"citation_author\" content=\"Ada Lovelace\">",
            "<meta name=\"citation_doi\" content=\"10.1000/clean.1\">",
            "<meta name=\"citation_pdf_url\" content=\"/paper.pdf\">"
        );
        let r1 = post(json!({
            "url": "https://journal.example/paper",
            "html": html,
            "enrich": false
        }));
        assert_eq!(r1.status, 201);
        let j1: Value = serde_json::from_slice(&r1.body).unwrap();
        assert_eq!(j1["item"]["data"]["title"], "Clean Room Metadata");
        assert_eq!(j1["pdfUrl"], "https://journal.example/paper.pdf");

        let r2 = post(json!({
            "url": "https://journal.example/paper",
            "html": html,
            "enrich": false
        }));
        assert_eq!(r2.status, 200);
        let j2: Value = serde_json::from_slice(&r2.body).unwrap();
        assert_eq!(j2["existingKey"], j1["item"]["data"]["key"]);
    }

    struct PdfHttp {
        status: u16,
        body: Vec<u8>,
        urls: RefCell<Vec<String>>,
    }
    impl HttpBackend for PdfHttp {
        fn send(&self, req: zn_base::traits::HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
            self.urls.borrow_mut().push(req.url);
            Ok(zn_base::traits::HttpResponse {
                status: self.status,
                headers: BTreeMap::new(),
                body: self.body.clone(),
            })
        }
    }

    fn add_url_with_pdf(
        db: &RusqliteBackend,
        fs: &MemFs,
        http: &PdfHttp,
        body: Value,
    ) -> Value {
        let env = AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        };
        let net = NetOptions {
            retries: 0,
            backoff_ms: 0,
            ..Default::default()
        };
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        let req = ApiRequest {
            method: "POST".into(),
            path: "/api/add/url".into(),
            query: BTreeMap::new(),
            headers,
            body: Some(serde_json::to_vec(&body).unwrap()),
        };
        let res = handle_add_items_api(db, http, fs, &req, &env, &net, None).unwrap();
        assert_eq!(res.status, 201, "{}", String::from_utf8_lossy(&res.body));
        serde_json::from_slice(&res.body).unwrap()
    }

    const PDF_PAGE: &str = concat!(
        "<meta name=\"citation_title\" content=\"Attach Me\">",
        "<meta name=\"citation_author\" content=\"Ada Lovelace\">",
        "<meta name=\"citation_pdf_url\" content=\"/files/paper.pdf\">"
    );

    fn child_keys(db: &RusqliteBackend, parent: &str) -> Vec<String> {
        db.query_rows(
            "SELECT key FROM items WHERE parent_key = ?",
            &[SqlValue::Text(parent.to_owned())],
        )
        .unwrap()
        .iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect()
    }

    #[test]
    fn add_url_attach_pdf_downloads_and_stores_the_pdf_as_a_child_attachment() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let http = PdfHttp {
            status: 200,
            body: b"%PDF-1.4\n%%EOF\n".to_vec(),
            urls: RefCell::new(Vec::new()),
        };
        let j = add_url_with_pdf(
            &db,
            &fs,
            &http,
            json!({
                "url": "https://journal.example/paper",
                "html": PDF_PAGE,
                "enrich": false,
                "attachPdf": true
            }),
        );
        assert_eq!(j["pdfAttached"], true);
        assert!(j.get("pdfError").is_none());
        assert_eq!(
            http.urls.borrow().as_slice(),
            ["https://journal.example/files/paper.pdf"]
        );
        let parent = j["item"]["data"]["key"].as_str().unwrap();
        let kids = child_keys(&db, parent);
        assert_eq!(kids, vec![j["pdfAttachmentKey"].as_str().unwrap().to_owned()]);
        let att = get_item_detail(&db, &kids[0]).unwrap().unwrap();
        assert_eq!(att.data["contentType"], "application/pdf");
        assert_eq!(att.data["parentItem"], parent);
        assert_eq!(
            fs.read_bytes(&format!("/mem/storage/{}/paper.pdf", kids[0])).unwrap(),
            b"%PDF-1.4\n%%EOF\n"
        );
    }

    #[test]
    fn add_url_attach_pdf_failure_keeps_the_item_and_reports_the_error() {
        for (status, body, expected) in [
            (404u16, Vec::new(), "404"),
            (200, b"<html>login</html>".to_vec(), "did not return a PDF"),
        ] {
            let db = RusqliteBackend::open_library(":memory:").unwrap();
            let fs = MemFs::new();
            let http = PdfHttp {
                status,
                body,
                urls: RefCell::new(Vec::new()),
            };
            let j = add_url_with_pdf(
                &db,
                &fs,
                &http,
                json!({
                    "url": "https://journal.example/paper",
                    "html": PDF_PAGE,
                    "enrich": false,
                    "attachPdf": true
                }),
            );
            assert_eq!(j["item"]["data"]["title"], "Attach Me");
            assert_eq!(j["pdfAttached"], false);
            let err = j["pdfError"].as_str().unwrap();
            assert!(err.contains(expected), "{err}");
            assert!(child_keys(&db, j["item"]["data"]["key"].as_str().unwrap()).is_empty());
        }
    }

    #[test]
    fn add_url_without_attach_pdf_never_downloads() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let http = PdfHttp {
            status: 200,
            body: b"%PDF-1.4\n%%EOF\n".to_vec(),
            urls: RefCell::new(Vec::new()),
        };
        let j = add_url_with_pdf(
            &db,
            &fs,
            &http,
            json!({ "url": "https://journal.example/paper", "html": PDF_PAGE, "enrich": false }),
        );
        assert!(j.get("pdfAttached").is_none());
        assert!(http.urls.borrow().is_empty());
        assert_eq!(j["pdfUrl"], "https://journal.example/files/paper.pdf");
    }

    // ---- open-access fallback ------------------------------------------------

    const OA_PDF: &[u8] = b"%PDF-1.7\n%open access copy\n%%EOF\n";

    /// Answers with the first route whose pattern the request URL contains, else 404.
    struct RouteHttp {
        routes: Vec<(&'static str, u16, Vec<u8>)>,
        urls: RefCell<Vec<String>>,
    }
    impl RouteHttp {
        fn new(routes: Vec<(&'static str, u16, Vec<u8>)>) -> Self {
            Self {
                routes,
                urls: RefCell::new(Vec::new()),
            }
        }
        fn seen(&self) -> Vec<String> {
            self.urls.borrow().clone()
        }
    }
    impl HttpBackend for RouteHttp {
        fn send(&self, req: zn_base::traits::HttpRequest) -> CoreResult<zn_base::traits::HttpResponse> {
            self.urls.borrow_mut().push(req.url.clone());
            let (status, body) = self
                .routes
                .iter()
                .find(|(pattern, _, _)| req.url.contains(*pattern))
                .map(|(_, status, body)| (*status, body.clone()))
                .unwrap_or((404, Vec::new()));
            Ok(zn_base::traits::HttpResponse {
                status,
                headers: BTreeMap::new(),
                body,
            })
        }
    }

    fn json_body(v: Value) -> Vec<u8> {
        v.to_string().into_bytes()
    }

    fn test_env() -> AddFileEnv {
        AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        }
    }

    fn test_net() -> NetOptions {
        NetOptions {
            retries: 0,
            backoff_ms: 0,
            ..Default::default()
        }
    }

    fn post_add_url_via(
        db: &RusqliteBackend,
        fs: &MemFs,
        http: &dyn HttpBackend,
        body: Value,
    ) -> (u16, Value) {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        let req = ApiRequest {
            method: "POST".into(),
            path: "/api/add/url".into(),
            query: BTreeMap::new(),
            headers,
            body: Some(serde_json::to_vec(&body).unwrap()),
        };
        let res =
            handle_add_items_api(db, http, fs, &req, &test_env(), &test_net(), None).unwrap();
        (res.status, serde_json::from_slice(&res.body).unwrap())
    }

    const OA_PAYWALL_PAGE: &str = concat!(
        "<meta name=\"citation_title\" content=\"Paywalled Paper\">",
        "<meta name=\"citation_author\" content=\"Ada Lovelace\">",
        "<meta name=\"citation_doi\" content=\"10.1000/oa.paywall\">",
        "<meta name=\"citation_pdf_url\" content=\"/files/paper.pdf\">"
    );

    #[test]
    fn add_url_attach_pdf_falls_back_to_open_access_when_the_page_link_is_a_paywall() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let http = RouteHttp::new(vec![
            (
                "journal.example/files/paper.pdf",
                200,
                b"<html>Buy this article</html>".to_vec(),
            ),
            (
                "europepmc/webservices/rest/search",
                200,
                json_body(json!({ "resultList": { "result": [{ "pmcid": "PMC7654321" }] } })),
            ),
            ("accid=PMC7654321&blobtype=pdf", 200, OA_PDF.to_vec()),
        ]);
        let (status, j) = post_add_url_via(
            &db,
            &fs,
            &http,
            json!({
                "url": "https://journal.example/paper",
                "html": OA_PAYWALL_PAGE,
                "enrich": false,
                "attachPdf": true
            }),
        );
        assert_eq!(status, 201, "{j}");
        assert_eq!(j["pdfAttached"], true);
        assert!(j.get("pdfError").is_none(), "{j}");
        let seen = http.seen();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[0], "https://journal.example/files/paper.pdf");
        assert!(seen[1].contains("DOI%3A%2210.1000%2Foa.paywall%22"), "{}", seen[1]);
        assert!(
            seen[2].starts_with("https://europepmc.org/backend/ptpmcrender.fcgi?")
                && seen[2].contains("accid=PMC7654321"),
            "{}",
            seen[2]
        );
        let parent = j["item"]["data"]["key"].as_str().unwrap();
        let kids = child_keys(&db, parent);
        assert_eq!(kids, vec![j["pdfAttachmentKey"].as_str().unwrap().to_owned()]);
        assert_eq!(
            fs.read_bytes(&format!("/mem/storage/{}/document.pdf", kids[0])).unwrap(),
            OA_PDF
        );
    }

    #[test]
    fn add_url_attach_pdf_uses_the_arxiv_id_of_an_abstract_page_without_a_pdf_link() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let http = RouteHttp::new(vec![("arxiv.org/pdf/2301.00001.pdf", 200, OA_PDF.to_vec())]);
        let (status, j) = post_add_url_via(
            &db,
            &fs,
            &http,
            json!({
                "url": "https://journal.example/abstract",
                "html": concat!(
                    "<meta name=\"citation_title\" content=\"Abstract Only\">",
                    "<meta name=\"citation_author\" content=\"Ada Lovelace\">",
                    "<meta name=\"citation_doi\" content=\"10.1000/abstract.1\">",
                    "<meta name=\"citation_arxiv_id\" content=\"2301.00001v2\">"
                ),
                "enrich": false,
                "attachPdf": true
            }),
        );
        assert_eq!(status, 201, "{j}");
        assert!(j.get("pdfUrl").is_none(), "{j}");
        assert_eq!(j["pdfAttached"], true);
        assert_eq!(http.seen(), vec!["https://arxiv.org/pdf/2301.00001.pdf"]);
        let parent = j["item"]["data"]["key"].as_str().unwrap();
        let kids = child_keys(&db, parent);
        assert_eq!(kids.len(), 1);
        assert_eq!(
            fs.read_bytes(&format!("/mem/storage/{}/2301.00001.pdf", kids[0])).unwrap(),
            OA_PDF
        );
    }

    #[test]
    fn add_url_attach_pdf_resolves_a_pubmed_page_through_europe_pmc_open_access_links() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let listed = json!({ "resultList": { "result": [{
            "pmcid": "PMC1234567",
            "fullTextUrlList": { "fullTextUrl": [
                { "documentStyle": "html", "availabilityCode": "OA", "url": "https://europepmc.org/articles/PMC1234567" },
                { "documentStyle": "pdf", "availabilityCode": "S", "url": "https://publisher.example/subscription.pdf" },
                { "documentStyle": "pdf", "availabilityCode": "OA", "url": "https://europepmc.org/articles/PMC1234567?pdf=render" }
            ] }
        }] } });
        let http = RouteHttp::new(vec![
            ("europepmc/webservices/rest/search", 200, json_body(listed)),
            ("ptpmcrender.fcgi", 404, Vec::new()),
            ("PMC1234567?pdf=render", 200, OA_PDF.to_vec()),
        ]);
        let (status, j) = post_add_url_via(
            &db,
            &fs,
            &http,
            json!({
                "url": "https://pubmed.example/31452104",
                "html": concat!(
                    "<meta name=\"citation_title\" content=\"PubMed Only\">",
                    "<meta name=\"citation_author\" content=\"Ada Lovelace\">",
                    "<meta name=\"citation_pmid\" content=\"31452104\">"
                ),
                "enrich": false,
                "attachPdf": true
            }),
        );
        assert_eq!(status, 201, "{j}");
        assert_eq!(j["pdfAttached"], true, "{j}");
        let seen = http.seen();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert!(seen[0].contains("EXT_ID%3A31452104"), "{}", seen[0]);
        assert!(seen[1].contains("ptpmcrender.fcgi"), "{}", seen[1]);
        assert_eq!(seen[2], "https://europepmc.org/articles/PMC1234567?pdf=render");
    }

    #[test]
    fn add_url_attach_pdf_adds_the_pdf_to_an_existing_item_that_has_none() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let http = RouteHttp::new(vec![("journal.example/files/paper.pdf", 200, OA_PDF.to_vec())]);
        let page = |attach: bool| {
            json!({
                "url": "https://journal.example/paper",
                "html": OA_PAYWALL_PAGE,
                "enrich": false,
                "attachPdf": attach
            })
        };

        let (status, first) = post_add_url_via(&db, &fs, &http, page(false));
        assert_eq!(status, 201, "{first}");
        let key = first["item"]["data"]["key"].as_str().unwrap().to_owned();
        assert!(child_keys(&db, &key).is_empty());

        let (status, second) = post_add_url_via(&db, &fs, &http, page(true));
        assert_eq!(status, 200, "{second}");
        assert_eq!(second["existingKey"], key.as_str());
        assert_eq!(second["pdfAttached"], true, "{second}");
        let kids = child_keys(&db, &key);
        assert_eq!(kids, vec![second["pdfAttachmentKey"].as_str().unwrap().to_owned()]);
        assert_eq!(
            fs.read_bytes(&format!("/mem/storage/{}/paper.pdf", kids[0])).unwrap(),
            OA_PDF
        );

        // The item now has a stored PDF: a third capture downloads nothing.
        let downloads = http.seen().len();
        let (status, third) = post_add_url_via(&db, &fs, &http, page(true));
        assert_eq!(status, 200, "{third}");
        assert_eq!(third["existingKey"], key.as_str());
        assert!(third.get("pdfAttached").is_none(), "{third}");
        assert_eq!(http.seen().len(), downloads);
        assert_eq!(child_keys(&db, &key).len(), 1);
    }

    fn oa_attach(
        db: &RusqliteBackend,
        http: &dyn HttpBackend,
        fs: &MemFs,
        email: Option<&str>,
        direct_url: Option<&str>,
        ids: &OaIdentifiers,
    ) -> Result<ItemDetail, Option<String>> {
        PdfAttempts::new(db, http, fs, &test_env(), "PARENT01").attach(
            &test_net(),
            email,
            direct_url,
            ids,
        )
    }

    fn parent_item(db: &RusqliteBackend) {
        create_item(
            db,
            json!({ "itemType": "journalArticle", "title": "Parent" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("PARENT01".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }

    #[test]
    fn open_access_fallback_tries_unpaywall_when_an_email_is_configured() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        parent_item(&db);
        let fs = MemFs::new();
        let http = RouteHttp::new(vec![
            (
                "europepmc/webservices/rest/search",
                200,
                json_body(json!({ "resultList": { "result": [] } })),
            ),
            (
                "api.unpaywall.org/v2/10.1000/up.1?email=me%40example.edu",
                200,
                json_body(json!({
                    "best_oa_location": { "url_for_pdf": null },
                    "oa_locations": [
                        { "url_for_pdf": null },
                        { "url_for_pdf": "https://repo.example.org/up/paper.pdf" }
                    ]
                })),
            ),
            ("repo.example.org/up/paper.pdf", 200, OA_PDF.to_vec()),
        ]);
        let ids = OaIdentifiers {
            doi: Some("10.1000/up.1".into()),
            ..Default::default()
        };
        let att = oa_attach(&db, &http, &fs, Some("me@example.edu"), None, &ids).unwrap();
        assert_eq!(att.data["parentItem"], "PARENT01");
        assert_eq!(att.data["contentType"], "application/pdf");
        assert_eq!(http.seen().len(), 3, "{:?}", http.seen());

        // Without an email Unpaywall is never asked.
        let http = RouteHttp::new(Vec::new());
        let failed = oa_attach(&db, &http, &fs, None, None, &ids);
        assert_eq!(failed.unwrap_err().as_deref(), Some(NO_OPEN_ACCESS_PDF));
        assert!(http.seen().iter().all(|u| !u.contains("unpaywall")), "{:?}", http.seen());
    }

    #[test]
    fn open_access_fallback_uses_crossref_preprint_and_pdf_links() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        parent_item(&db);
        let fs = MemFs::new();
        let http = RouteHttp::new(vec![
            (
                "api.crossref.org/works/10.1000/cr.1",
                200,
                json_body(json!({ "message": {
                    "relation": { "has-preprint": [{ "id-type": "doi", "id": "10.48550/arXiv.2402.00007" }] },
                    "link": [
                        { "URL": "https://publisher.example/cr.xml", "content-type": "text/xml" },
                        { "URL": "https://publisher.example/cr.pdf", "content-type": "application/pdf" }
                    ]
                } })),
            ),
            ("publisher.example/cr.pdf", 200, OA_PDF.to_vec()),
        ]);
        let ids = OaIdentifiers {
            doi: Some("10.1000/cr.1".into()),
            ..Default::default()
        };
        oa_attach(&db, &http, &fs, None, None, &ids).unwrap();
        let seen = http.seen();
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(seen[1].contains("api.crossref.org/works/10.1000/cr.1"), "{}", seen[1]);
        assert_eq!(seen[2], "https://arxiv.org/pdf/2402.00007.pdf");
        assert_eq!(seen[3], "https://publisher.example/cr.pdf");
    }

    #[test]
    fn open_access_fallback_reports_what_failed() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        parent_item(&db);
        let fs = MemFs::new();
        let doi = OaIdentifiers {
            doi: Some("10.1000/none.1".into()),
            ..Default::default()
        };
        let run = |http: &RouteHttp, direct: Option<&str>, ids: &OaIdentifiers| {
            oa_attach(&db, http, &fs, None, direct, ids).unwrap_err()
        };

        // Nothing to try.
        let http = RouteHttp::new(Vec::new());
        assert_eq!(run(&http, None, &OaIdentifiers::default()), None);
        assert!(http.seen().is_empty());

        // Identifiers but no open-access copy anywhere.
        assert_eq!(run(&http, None, &doi).as_deref(), Some(NO_OPEN_ACCESS_PDF));

        // The page link's own failure wins over the generic notice.
        let paywall = RouteHttp::new(vec![("journal.example/p.pdf", 200, b"<html></html>".to_vec())]);
        let err = run(&paywall, Some("https://journal.example/p.pdf"), &doi).unwrap();
        assert!(err.contains("did not return a PDF"), "{err}");

        // A non-PDF body from an open-access source is never stored.
        let html_copy = RouteHttp::new(vec![
            ("api.crossref.org", 200, json_body(json!({ "message": { "link": [
                { "URL": "https://publisher.example/x.pdf", "content-type": "application/pdf" }
            ] } }))),
            ("publisher.example/x.pdf", 200, b"<html>login</html>".to_vec()),
        ]);
        assert_eq!(run(&html_copy, None, &doi).as_deref(), Some(NO_OPEN_ACCESS_PDF));
        assert!(child_keys(&db, "PARENT01").is_empty());
    }

    #[test]
    fn open_access_identifiers_are_read_from_fields_extra_and_urls() {
        let ids = |v: Value| oa_identifiers(v.as_object().unwrap());
        assert_eq!(
            ids(json!({
                "DOI": "https://doi.org/10.1000/ABC",
                "extra": "PMID: 31452104\nPMCID: pmc7654321\narXiv:2301.00001 [cs.CL]"
            })),
            OaIdentifiers {
                doi: Some("10.1000/abc".into()),
                pmid: Some("31452104".into()),
                pmcid: Some("PMC7654321".into()),
                arxiv: Some("2301.00001".into()),
            }
        );
        assert_eq!(
            ids(json!({ "url": "https://pubmed.ncbi.nlm.nih.gov/31452104/" })).pmid.as_deref(),
            Some("31452104")
        );
        assert_eq!(
            ids(json!({ "url": "https://www.ncbi.nlm.nih.gov/pmc/articles/PMC555/" }))
                .pmcid
                .as_deref(),
            Some("PMC555")
        );
        assert_eq!(
            ids(json!({ "url": "https://arxiv.org/abs/2301.00001v3" })).arxiv.as_deref(),
            Some("2301.00001")
        );
        assert_eq!(
            ids(json!({ "DOI": "10.48550/arXiv.2301.00001" })).arxiv.as_deref(),
            Some("2301.00001")
        );
        assert!(ids(json!({ "title": "A web page", "url": "https://example.com/a" })).is_empty());
    }
}
